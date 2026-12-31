//! Index provider receipts once for all reviews of this thread.
use super::{Binding, Result, Status, Turn, stale};
use crate::dispatch::runs::roster::Prompt;
use std::collections::{BTreeMap, BTreeSet};

struct Evidence {
    latest: Turn,
    notice: Prompt,
}

/// An authorized, complete view of the relevant native attempts on a thread.
pub struct Turns {
    pub(super) binding: Binding,
    pub(super) session: u64,
    attempts: BTreeMap<[u8; 16], Evidence>,
}

impl Turns {
    /// Turn IDs must be unique on the thread. Ordinals must be unique
    /// within an attempt. Record an unresolved send as `Status::Uncertain`.
    ///
    /// # Errors
    /// Rejects incomplete bindings, duplicate IDs and ambiguous ordering.
    pub fn observe(binding: Binding, session: u64, turns: &[Turn]) -> Result<Self> {
        if !binding.complete() {
            return Err(stale());
        }
        let mut ids = BTreeSet::new();
        let mut ordinals = BTreeSet::new();
        let mut attempts = BTreeMap::new();
        for &turn in turns {
            if !ids.insert(turn.id) || !ordinals.insert((turn.attempt, turn.ordinal)) {
                return Err(stale());
            }
            let entry = attempts.entry(turn.attempt).or_insert(Evidence {
                latest: turn,
                notice: Prompt::Unsent,
            });
            if turn.ordinal > entry.latest.ordinal {
                entry.latest = turn;
            }
            if turn.status == Status::Completed {
                entry.notice = Prompt::Delivered;
            } else if turn.status != Status::Dropped && entry.notice != Prompt::Delivered {
                entry.notice = Prompt::Uncertain;
            }
        }
        Ok(Self {
            binding,
            session,
            attempts,
        })
    }

    /// The highest native ordinal for this exact supervisor attempt.
    #[must_use]
    pub fn latest(&self, attempt: [u8; 16]) -> Option<Turn> {
        self.attempts.get(&attempt).map(|e| e.latest)
    }

    /// Build a roster receipt for one run. Include only attempts offered
    /// the same complete set of notices, including those replaced by steering.
    /// Supply `Prompt::Compaction` separately for maintenance commands.
    /// An offered attempt with no receipt remains uncertain.
    #[must_use]
    pub fn notice(&self, offered: &[[u8; 16]]) -> Prompt {
        let mut receipt = Prompt::Unsent;
        for key in offered {
            match self.attempts.get(key).map(|e| e.notice) {
                Some(Prompt::Delivered) => return Prompt::Delivered,
                Some(Prompt::Unsent) => {}
                _ => receipt = Prompt::Uncertain,
            }
        }
        receipt
    }
}
