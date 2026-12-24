//! Host-persisted conversation recovery. No native continuation, binding,
//! queued draft, credential or attachment is automatically serialized.
use super::{Entry, Record, Thread, stale};
use crate::relay::Result;
use serde::{Deserialize, Serialize};

#[cfg(feature = "workflow-sqlite")]
pub mod offline;
pub mod stream;

/// Private host storage. Persist atomically under the correct workspace
/// and account. Review text and checkpoint references before storing.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Snapshot {
    version: u8,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    archive: Option<super::archive::Status>,
    high_water: u64,
    pub history: Vec<Record>,
    pub interrupted: Option<Record>,
}

impl<S> Thread<S> {
    /// Capture journal state including an interrupted turn. Restoring a
    /// snapshot never replay-submits that turn.
    #[must_use]
    pub fn snapshot(&self) -> Snapshot {
        self.snapshot_with(self.active.as_ref().map(|a| a.record.clone()))
    }

    fn snapshot_with(&self, interrupted: Option<Record>) -> Snapshot {
        Snapshot {
            version: super::archive::version(self.archive.is_some()),
            archive: self.archive,
            high_water: self.next,
            history: self.history.clone(),
            interrupted,
        }
    }

    /// Return the interrupted turn separately for reconciliation. Preserve
    /// monotone attempt IDs across compaction, rewind and interruption.
    ///
    /// # Errors
    /// Rejects unsupported versions and inconsistent or reused identifiers.
    pub fn recover(snapshot: Snapshot) -> Result<(Self, Option<Record>)> {
        let mut thread = Self::import(snapshot.history)?;
        if snapshot.version != super::archive::version(snapshot.archive.is_some())
            || snapshot.archive.is_some_and(|status| {
                snapshot.interrupted.is_some() || !status.matches(snapshot.high_water, thread.next)
            })
            || thread.next > snapshot.high_water
            || snapshot
                .interrupted
                .as_ref()
                .is_some_and(|r| r.id <= thread.next || r.id != snapshot.high_water)
        {
            return Err(stale());
        }
        thread.next = snapshot.high_water;
        thread.archive = snapshot.archive;
        Ok((thread, snapshot.interrupted))
    }

    /// Retrieve a bounded page before an exclusive turn ID. Entries remain
    /// chronological. Supply the first returned ID to page backwards.
    #[must_use]
    pub fn before(&self, exclusive: Option<u64>, count: usize) -> &[Record] {
        let end = exclusive.map_or(self.history.len(), |id| {
            self.history.partition_point(|r| r.id < id)
        });
        &self.history[end.saturating_sub(count)..end]
    }
}

#[cfg(feature = "sessions")]
impl super::Handoff<'_> {
    /// Select ordinary conversation text for a fresh inference request.
    /// Summaries and activity never silently acquire a user or system role.
    pub fn messages(&self) -> impl Iterator<Item = crate::sessions::inference::History<'_>> {
        use crate::sessions::inference::History;
        self.records
            .iter()
            .flat_map(|r| r.messages)
            .filter_map(|entry| match entry.role {
                super::Role::User => Some(History::User(&entry.text)),
                super::Role::Assistant => Some(History::Assistant(&entry.text)),
                super::Role::Summary | super::Role::Activity => None,
            })
    }
}

/// One host-sanitized timeline item. Sequence numbers belong to one log.
/// Persist each item before publishing its cursor.
#[derive(Clone, Serialize, Deserialize)]
pub struct Item {
    pub cursor: u64,
    pub turn: u64,
    pub entry: Entry,
}

#[derive(Default)]
pub struct Timeline {
    cursor: u64,
    items: Vec<Item>,
}

impl Timeline {
    /// Rebuild a retained suffix after an acknowledged cursor.
    ///
    /// # Errors
    /// Rejects sequence gaps, duplicates and invalid turn IDs.
    pub fn replay(after: u64, items: Vec<Item>) -> Result<Self> {
        let mut cursor = after;
        for item in &items {
            cursor = cursor.checked_add(1).ok_or_else(stale)?;
            if item.cursor != cursor || item.turn == 0 {
                return Err(stale());
            }
        }
        Ok(Self { cursor, items })
    }

    /// Commit to the host sink before making the event visible in memory.
    ///
    /// # Errors
    /// Rejects invalid turns, cursor exhaustion and failed persistence.
    pub fn append(
        &mut self,
        turn: u64,
        entry: Entry,
        persist: impl FnOnce(&Item) -> Result<()>,
    ) -> Result<u64> {
        if turn == 0 {
            return Err(stale());
        }
        let cursor = self.cursor.checked_add(1).ok_or_else(stale)?;
        let item = Item {
            cursor,
            turn,
            entry,
        };
        persist(&item)?;
        self.items.push(item);
        self.cursor = cursor;
        Ok(cursor)
    }

    /// # Errors
    /// Refuses a future cursor or a gap in the retained window.
    pub fn after(&self, cursor: u64) -> Result<&[Item]> {
        let distance = self
            .cursor
            .checked_sub(cursor)
            .and_then(|d| usize::try_from(d).ok())
            .ok_or_else(stale)?;
        Ok(&self.items[self.items.len().checked_sub(distance).ok_or_else(stale)?..])
    }
}
