//! In-order ACP v1 compaction replay with a caller-selected input budget.
//! History, source text and earlier timeline entries belong to the caller.
use super::{
    Error, id,
    view::{Compaction, Observation},
};
use crate::acp::Update;
use serde_json::Value;

/// One stable timeline position. Treat metadata and errors as private.
pub struct Entry {
    pub owner: String,
    pub key: String,
    pub status: String,
    pub summary: Vec<Value>,
    pub error: Option<Value>,
    pub metadata: Option<Value>,
    pub automatic: Option<bool>,
}

pub struct Timeline {
    session: String,
    entries: Vec<Entry>,
    positions: std::collections::BTreeMap<(String, String), usize>,
    capacity: usize,
    remaining: usize,
}

fn patch(target: &mut Option<Value>, value: Option<&Value>) {
    if let Some(item) = value {
        *target = (!item.is_null()).then(|| item.clone());
    }
}

impl Timeline {
    /// Count complete encoded update payloads against the input budget,
    /// including later replacements and clear operations.
    #[must_use]
    pub fn new(session: &str, capacity: usize, bytes: usize) -> Self {
        Self {
            session: session.into(),
            entries: Vec::new(),
            positions: std::collections::BTreeMap::new(),
            capacity,
            remaining: bytes,
        }
    }

    #[must_use]
    pub fn entries(&self) -> &[Entry] {
        &self.entries
    }

    /// Upsert a replayed or live compaction and return its original index.
    /// An unrelated update for this session has no effect.
    ///
    /// # Errors
    /// Rejects invalid scope, malformed updates and exhausted budgets
    /// before changing the projected state.
    pub fn apply(&mut self, update: &Update) -> Result<Option<usize>, Error> {
        if update.session != self.session {
            return Err(Error::Scope);
        }
        let observation = Observation::parse(update)?;
        let Some(event) = observation.compaction else {
            return Ok(None);
        };
        let data = &update.data;
        let cost = serde_json::to_vec(data).map_err(|_| Error::Invalid)?.len();
        let remaining = self.remaining.checked_sub(cost).ok_or(Error::Limit)?;
        let owner = observation.child.map_or(self.session.as_str(), |c| c.id);
        let (key, status) = match &event {
            Compaction::Marker { key, .. } => (
                *key,
                Some(id(&data["_meta"]["opencode/compaction"]["status"])?),
            ),
            Compaction::Chunk { key, .. } => (*key, None),
            Compaction::Update { key, .. } => (*key, Some(id(&data["status"])?)),
        };
        let identity = (owner.to_owned(), key.to_owned());
        let index = if let Some(index) = self.positions.get(&identity) {
            *index
        } else {
            let slot = self.entries.len();
            if slot >= self.capacity {
                return Err(Error::Limit);
            }
            self.entries.push(Entry {
                owner: owner.into(),
                key: key.into(),
                status: "in_progress".into(),
                summary: Vec::new(),
                error: None,
                metadata: None,
                automatic: None,
            });
            self.positions.insert(identity, slot);
            slot
        };
        let entry = &mut self.entries[index];
        if let Some(status) = status {
            status.clone_into(&mut entry.status);
        }
        match event {
            Compaction::Chunk { content, .. } => entry.summary.push(content.clone()),
            Compaction::Marker { automatic, .. } => {
                entry.automatic = Some(automatic);
                patch(
                    &mut entry.error,
                    data["_meta"]["opencode/compaction"].get("error"),
                );
            }
            Compaction::Update { summary, .. } => {
                if let Some(items) = summary {
                    entry.summary = items.to_vec();
                }
                patch(&mut entry.error, data.get("error"));
                patch(&mut entry.metadata, data.get("_meta"));
            }
        }
        self.remaining = remaining;
        Ok(Some(index))
    }
}
