//! Host-driven conversation scheduling. Nothing starts a process, persists
//! history or inserts text. Use a separate thread for each delegated agent.

pub mod journal;
pub mod t3;
mod tasks;
pub mod workspace;
pub use tasks::{Task, Tasks};

use crate::relay::{Result, error};
use serde_json::Value;
use std::collections::VecDeque;

/// Host-selected identity for reusing a native session. Use opaque identifiers,
/// never credentials. Models may change within the same binding.
#[derive(Clone, PartialEq, Eq)]
pub struct Binding {
    pub agent: String,
    pub account: String,
    pub workspace: String,
    pub environment: String,
}

/// Content waiting for the host to deliver. Attachments are never retained in
/// portable history. The application chooses its own attachment representation.
#[derive(Clone, Default)]
pub struct Draft {
    pub text: String,
    pub attachments: Vec<Value>,
}

/// Caller-approved portable history. Only complete entries are transferred.
#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub struct Entry {
    pub role: Role,
    pub text: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    User,
    Assistant,
    Activity,
    Summary,
}

/// One turn including any follow-ups and partial assistant output the host kept.
#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub struct Record {
    pub id: u64,
    pub messages: Vec<Entry>,
    /// A reference to a host-owned snapshot. No filesystem access is implied.
    pub checkpoint: Option<String>,
}

/// An approved record without host-only checkpoint metadata.
#[derive(serde::Serialize)]
pub struct Portable<'a> {
    pub id: u64,
    pub messages: &'a [Entry],
}

impl Record {
    fn portable(&self) -> Portable<'_> {
        Portable {
            id: self.id,
            messages: &self.messages,
        }
    }
}

/// Selection for a provider switch, restart or branch. The caller controls
/// disclosure, rendering and budget units, including the cost of attachments.
pub struct Handoff<'a> {
    pub records: Vec<Portable<'a>>,
    pub omitted: usize,
    pub remaining: usize,
}

/// A claimed delivery. The native continuation belongs only to this attempt.
pub struct Delivery<S> {
    pub id: u64,
    pub draft: Draft,
    pub resume: Option<S>,
}

struct Active {
    binding: Binding,
    record: Record,
}

/// A single ordered conversation. `S` is an opaque, application-owned native
/// continuation such as `relay::Resume`. Persist only explicitly approved data.
pub struct Thread<S> {
    next: u64,
    queue: VecDeque<Draft>,
    history: Vec<Record>,
    active: Option<Active>,
    continuation: Option<(Binding, S)>,
}

impl<S> Default for Thread<S> {
    fn default() -> Self {
        Self {
            next: 0,
            queue: VecDeque::new(),
            history: Vec::new(),
            active: None,
            continuation: None,
        }
    }
}

fn busy() -> crate::relay::Error {
    error("agent_busy", "Finish or stop the active turn first")
}

fn stale() -> crate::relay::Error {
    error("agent_turn", "Unknown or stale turn")
}

impl<S> Thread<S> {
    /// The application may enqueue, edit, reorder, stash or remove drafts.
    pub fn queue(&mut self) -> &mut VecDeque<Draft> {
        &mut self.queue
    }

    #[must_use]
    pub fn history(&self) -> &[Record] {
        &self.history
    }

    /// Restore or import approved records without inheriting native authority.
    ///
    /// # Errors
    /// Record IDs must be positive and strictly increasing.
    pub fn import(records: Vec<Record>) -> Result<Self> {
        let mut next = 0;
        for record in &records {
            if record.id <= next {
                return Err(stale());
            }
            next = record.id;
        }
        Ok(Self {
            next,
            history: records,
            ..Self::default()
        })
    }

    /// Claim the oldest draft for exactly one attempt. Use a fresh session when
    /// changing provider, account, workspace or host. A forced restart also
    /// discards the native continuation. No history is attached automatically.
    ///
    /// # Errors
    /// Refuses an incomplete binding, a second active turn or an empty queue.
    pub fn begin(&mut self, binding: Binding, fresh: bool) -> Result<Delivery<S>> {
        if [
            &binding.agent,
            &binding.account,
            &binding.workspace,
            &binding.environment,
        ]
        .iter()
        .any(|value| value.trim().is_empty())
        {
            return Err(error("agent_binding", "Incomplete session binding"));
        }
        if self.active.is_some() {
            return Err(busy());
        }
        let id = self.next.checked_add(1).ok_or_else(stale)?;
        let draft = self
            .queue
            .pop_front()
            .ok_or_else(|| error("agent_queue", "No queued draft"))?;
        self.next = id;
        let resume = self
            .continuation
            .take()
            .filter(|(owner, _)| !fresh && owner == &binding)
            .map(|(_, s)| s);
        self.active = Some(Active {
            binding,
            record: Record {
                id,
                messages: vec![Entry {
                    role: Role::User,
                    text: draft.text.clone(),
                }],
                checkpoint: None,
            },
        });
        Ok(Delivery { id, draft, resume })
    }

    /// Record a successfully delivered steering message or an approved excerpt
    /// of output, including partial work. This method never calls the provider.
    ///
    /// # Errors
    /// Refuses events belonging to a different or settled attempt.
    pub fn record(&mut self, turn: u64, entry: Entry) -> Result<()> {
        let active = self
            .active
            .as_mut()
            .filter(|a| a.record.id == turn)
            .ok_or_else(stale)?;
        active.record.messages.push(entry);
        Ok(())
    }

    /// Claim the first queued message for a host that supports mid-turn input.
    /// The host must authorize steering before calling this. A failed delivery
    /// may be partial, so it is never queued for automatic retry.
    ///
    /// # Errors
    /// Requires the current turn, a queued message and successful delivery.
    pub fn steer(&mut self, turn: u64, send: impl FnOnce(&Draft) -> Result<()>) -> Result<()> {
        if self.active.as_ref().is_none_or(|a| a.record.id != turn) {
            return Err(stale());
        }
        let draft = self
            .queue
            .pop_front()
            .ok_or_else(|| error("agent_queue", "No queued draft"))?;
        send(&draft)?;
        self.record(
            turn,
            Entry {
                role: Role::User,
                text: draft.text,
            },
        )
    }

    /// Settle the active turn after the host confirms its outcome. Pass no
    /// continuation for interrupted work or an ambiguous delivery.
    ///
    /// # Errors
    /// Refuses a stale or repeated completion.
    pub fn finish(
        &mut self,
        turn: u64,
        resume: Option<S>,
        checkpoint: Option<String>,
    ) -> Result<()> {
        if self.active.as_ref().is_none_or(|a| a.record.id != turn) {
            return Err(stale());
        }
        let mut active = self.active.take().ok_or_else(stale)?;
        active.record.checkpoint = checkpoint;
        self.history.push(active.record);
        self.continuation = resume.map(|s| (active.binding, s));
        Ok(())
    }

    fn through(&self, turn: u64) -> Result<usize> {
        if turn == 0 {
            return Ok(0);
        }
        self.history
            .binary_search_by_key(&turn, |record| record.id)
            .map(|index| index + 1)
            .map_err(|_| stale())
    }

    /// Start an independent branch through a settled turn. Queued drafts,
    /// native session state and host checkpoint handles stay with the parent.
    ///
    /// # Errors
    /// Requires a retained turn or zero for an empty branch.
    pub fn fork(&self, turn: u64) -> Result<Self> {
        let mut records = self.history[..self.through(turn)?].to_vec();
        for record in &mut records {
            record.checkpoint = None;
        }
        Self::import(records)
    }

    /// Detach later records and invalidate native state. The host decides how
    /// to restore any workspace snapshot and whether to keep pending drafts.
    ///
    /// # Errors
    /// Requires an idle thread and a retained turn or zero.
    pub fn rewind(&mut self, turn: u64) -> Result<Vec<Record>> {
        if self.active.is_some() {
            return Err(busy());
        }
        let index = self.through(turn)?;
        self.continuation = None;
        Ok(self.history.split_off(index))
    }

    /// Forget a prefix or replace it with an application-supplied summary.
    /// The next delivery starts fresh to avoid replaying forgotten context.
    ///
    /// # Errors
    /// Requires an idle thread and a retained boundary.
    pub fn compact(&mut self, through: u64, summary: Option<String>) -> Result<()> {
        if self.active.is_some() {
            return Err(busy());
        }
        let index = self.through(through)?;
        if index == 0 {
            return Err(stale());
        }
        let replacement = summary.map(|text| Record {
            id: through,
            messages: vec![Entry {
                role: Role::Summary,
                text,
            }],
            checkpoint: None,
        });
        self.history.splice(..index, replacement);
        self.continuation = None;
        Ok(())
    }

    /// Reserve the entire new request first. Prefer the original record
    /// and a recent suffix, preserving chronological order. Return `None` from
    /// the cost function to exclude a record from this handoff.
    ///
    /// # Errors
    /// The new request and its attachments must fit without truncation.
    pub fn handoff(
        &self,
        budget: usize,
        request_cost: usize,
        mut cost: impl FnMut(&Record) -> Option<usize>,
    ) -> Result<Handoff<'_>> {
        let mut remaining = budget
            .checked_sub(request_cost)
            .ok_or_else(|| error("agent_context", "New input exceeds the context budget"))?;
        let mut records = Vec::new();
        if let Some((first, rest)) = self.history.split_first() {
            let head = cost(first).filter(|n| *n <= remaining);
            if let Some(n) = head {
                remaining -= n;
            }
            for record in rest.iter().rev() {
                let Some(n) = cost(record) else { continue };
                if n > remaining {
                    break;
                }
                remaining -= n;
                records.push(record.portable());
            }
            if head.is_some() {
                records.push(first.portable());
            }
            records.reverse();
        }
        Ok(Handoff {
            omitted: self.history.len() - records.len(),
            records,
            remaining,
        })
    }
}
