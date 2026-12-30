//! Select native Pi turn boundaries without changing a session.
use super::{Log, invalid};
use crate::{
    pi::{
        Client,
        sessions::{Choice, Identity},
    },
    relay::{Result, error},
};
use std::collections::BTreeSet;

fn stale() -> crate::relay::Error {
    error(
        "pi_boundary",
        "Cannot establish the selected Pi history boundary",
    )
}

/// Reference recorded by the host when it observed a turn.
#[derive(Clone, Copy)]
pub enum Reference<'a> {
    /// No user entry was created for this turn.
    Absent,
    /// Native user entry on this branch.
    Entry(&'a str),
    /// The host recorded a turn but did not capture its native ID.
    Uncaptured,
}

/// A host turn from one provider thread. Times use the same millisecond
/// clock as the Pi entries. Include the native file when known.
#[derive(Clone, Copy)]
pub struct Turn<'a> {
    pub ordinal: u64,
    pub file: Option<&'a str>,
    pub reference: Reference<'a>,
    pub started: Option<i64>,
    pub completed: Option<i64>,
}

#[derive(Clone, Copy)]
pub enum Keep {
    /// Keep inherited history before the first turn of this thread.
    Inherited {
        created: i64,
    },
    /// Keep this turn, including steering messages before its completion.
    Through(u64),
    All,
}

struct Entry<'a> {
    id: &'a str,
    user: bool,
    label: bool,
    time: Option<i64>,
}

/// Borrowed from the last verified branch. Refresh before selecting a cut.
pub struct Branch<'a> {
    source: &'a Log,
    file: Option<&'a str>,
    items: Vec<Entry<'a>>,
}

impl Log {
    /// Supply a timestamp parser for this peer. Return Unix milliseconds
    /// or none for invalid timestamps. Exact entry selection needs no clock.
    ///
    /// # Errors
    /// Requires a successfully refreshed native log.
    pub fn branch(&self, mut millis: impl FnMut(&str) -> Option<i64>) -> Result<Branch<'_>> {
        let file = self.file.as_deref().ok_or_else(invalid)?;
        let items = self
            .entries
            .branch()
            .map(|entry| Entry {
                id: entry.id,
                user: entry.user,
                label: entry.label,
                time: entry.timestamp.and_then(&mut millis),
            })
            .collect();
        Ok(Branch {
            source: self,
            file: (!file.is_empty()).then_some(file),
            items,
        })
    }
}

pub struct Cut<'a> {
    source: &'a Log,
    retained: &'a [Entry<'a>],
    before: Option<&'a str>,
}

impl Cut<'_> {
    pub(in crate::pi) fn source(&self, client: &Client) -> Result<Identity> {
        if !std::sync::Arc::ptr_eq(&self.source.origin, &client.origin) {
            return Err(stale());
        }
        let file = self
            .source
            .file
            .as_ref()
            .filter(|path| !path.is_empty())
            .ok_or_else(stale)?;
        Ok(Identity {
            session: self.source.entries.session().into(),
            file: Some(file.clone()),
        })
    }

    pub(in crate::pi) fn unchanged(&self, log: &Log) -> bool {
        self.source
            .entries
            .branch()
            .map(|e| (e.id, e.user, e.label))
            .eq(log.entries.branch().map(|e| (e.id, e.user, e.label)))
    }

    /// Native user entry to fork before. None requests a complete copy.
    #[must_use]
    pub fn before(&self) -> Option<&str> {
        self.before
    }

    /// Last retained entry, including labels.
    #[must_use]
    pub fn head(&self) -> Option<&str> {
        self.retained.last().map(|item| item.id)
    }

    /// Select from a reviewed native fork menu. No default to a full
    /// copy if the required entry is missing.
    ///
    /// # Errors
    /// Refuses missing, duplicated or empty choices.
    pub fn choice(&self, choices: &[Choice]) -> Result<Option<Choice>> {
        let Some(id) = self.before else {
            return Ok(None);
        };
        let mut matches = choices.iter().filter(|item| item.entry == id);
        let item = matches.next().ok_or_else(stale)?;
        if item.text.is_empty() || matches.next().is_some() {
            return Err(stale());
        }
        Ok(Some(Choice {
            entry: item.entry.clone(),
            text: item.text.clone(),
        }))
    }

    /// Pi reissues label IDs on a fork. Compare the ordered IDs and user
    /// boundaries of other entries. Check files and authorization separately.
    #[must_use]
    pub fn matches(&self, destination: &Branch<'_>) -> bool {
        self.retained
            .iter()
            .filter(|e| !e.label)
            .map(|e| (e.id, e.user))
            .eq(destination
                .items
                .iter()
                .filter(|e| !e.label)
                .map(|e| (e.id, e.user)))
    }
}

impl Branch<'_> {
    fn index(&self, id: &str) -> Result<usize> {
        self.items
            .iter()
            .position(|e| e.id == id && e.user)
            .ok_or_else(stale)
    }

    fn split(&self, index: usize) -> Cut<'_> {
        Cut {
            source: self.source,
            retained: &self.items[..index],
            before: self.items.get(index).map(|e| e.id),
        }
    }

    /// Recover a checkpoint from a retained native user entry. A later
    /// user entry before completion was steering within the same turn.
    ///
    /// # Errors
    /// Refuses an inactive entry or insufficient time evidence.
    pub fn retained(&self, id: &str, completed: Option<i64>) -> Result<Cut<'_>> {
        for (index, item) in self.items.iter().enumerate().skip(self.index(id)? + 1) {
            if item.user && item.time.ok_or_else(stale)? >= completed.ok_or_else(stale)? {
                return Ok(self.split(index));
            }
        }
        Ok(self.split(self.items.len()))
    }

    /// Select the first discarded user entry on this branch. Supply the
    /// complete set of turns for one thread, in any order. A known file
    /// scopes its turns. Never open a path from this metadata.
    ///
    /// # Errors
    /// Refuses ambiguous ordinals, stale references, missing times for
    /// an estimated boundary and inconsistent turn intervals.
    pub fn select(&self, keep: Keep, turns: &[Turn<'_>]) -> Result<Cut<'_>> {
        let ordinal = match keep {
            Keep::All => return Ok(self.split(self.items.len())),
            Keep::Inherited { .. } => 0,
            Keep::Through(n) if n != 0 => n,
            Keep::Through(_) => return Err(invalid()),
        };
        if turns.len() > 100_000 {
            return Err(invalid());
        }
        let mut seen = BTreeSet::new();
        let mut target = None;
        let mut next: Option<&Turn<'_>> = None;
        for turn in turns {
            if turn.ordinal == 0
                || !seen.insert(turn.ordinal)
                || turn.started.zip(turn.completed).is_some_and(|(a, b)| a > b)
            {
                return Err(invalid());
            }
            let here = turn.file.is_none() || turn.file == self.file;
            if turn.ordinal == ordinal && here {
                target = Some(turn);
            }
            if turn.ordinal > ordinal
                && here
                && !matches!(turn.reference, Reference::Absent)
                && next.is_none_or(|other| turn.ordinal < other.ordinal)
            {
                next = Some(turn);
            }
        }
        if ordinal != 0 && target.is_none() {
            return Err(stale());
        }
        let start = match target.map(|t| t.reference) {
            Some(Reference::Entry(id)) => self.index(id)? + 1,
            _ => 0,
        };
        let Some(turn) = next else {
            return Ok(self.split(self.items.len()));
        };
        if let Reference::Entry(id) = turn.reference {
            let at = self.index(id)?;
            if at < start {
                return Err(stale());
            }
            return Ok(self.split(at));
        }
        let began = turn.started.ok_or_else(stale)?;
        let from = match keep {
            Keep::Inherited { created } => created.min(began),
            _ => target.and_then(|t| t.completed).unwrap_or(began),
        };
        let to = turn.completed.unwrap_or(i64::MAX);
        let mut first = None;
        for (index, item) in self.items.iter().enumerate().skip(start) {
            if item.user && (from..=to).contains(&item.time.ok_or_else(stale)?) {
                first.get_or_insert(index);
            }
        }
        Ok(self.split(first.ok_or_else(stale)?))
    }
}
