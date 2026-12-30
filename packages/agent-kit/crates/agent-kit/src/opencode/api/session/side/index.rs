//! Optional side-thread discovery for an authorized session list.
//! Keep one index per server, tenant and account. Drop it when a host
//! disconnects or loses its event cursor.
use super::{Action, Error, Metadata, Response, Value, data, identifier, validate};
use std::{
    collections::{BTreeMap, VecDeque},
    num::NonZeroUsize,
    sync::{Arc, Weak},
};

enum Entry {
    Resolving { origin: String, ticket: Weak<()> },
    Known { origin: String, side: bool },
}

impl Entry {
    fn origin(&self) -> &str {
        match self {
            Self::Known { origin, .. } | Self::Resolving { origin, .. } => origin,
        }
    }
}

/// One pending metadata read. Dropping this ticket permits another attempt.
pub struct Lookup {
    id: String,
    ticket: Arc<()>,
}

impl Lookup {
    /// Input for the published session metadata operation.
    ///
    /// # Errors
    /// Refuses invalid session identifiers.
    pub fn operation(&self) -> Result<(&'static str, Value), Error> {
        Action::Metadata.operation(&self.id)
    }
}

/// A local projection for list and deletion events. Forget evicted
/// sessions and provide a bound for retaining recently deleted parents.
pub struct Index {
    active: BTreeMap<String, Entry>,
    deleted: VecDeque<(String, Option<String>)>,
    limit: NonZeroUsize,
}

impl Index {
    #[must_use]
    pub fn new(recent_deletions: NonZeroUsize) -> Self {
        Self {
            active: BTreeMap::new(),
            deleted: VecDeque::new(),
            limit: recent_deletions,
        }
    }

    /// Start at most one lookup per previously unclassified fork. Supply
    /// the full session descriptor. A fresh descriptor after deletion
    /// starts a distinct lifetime, even if the server reuses the ID.
    ///
    /// # Errors
    /// Refuses malformed or conflicting fork ancestry.
    pub fn begin(&mut self, info: &Value) -> Result<Option<Lookup>, Error> {
        let id = identifier(&info["id"], "ses")?;
        if info["fork"].is_null() {
            if self.active.contains_key(id) {
                return Err(Error::Response);
            }
            self.forget(id);
            return Ok(None);
        }
        let origin = identifier(&info["fork"]["sessionID"], "ses")?;
        validate(origin, info)?;
        if let Some(entry) = self.active.get(id) {
            if entry.origin() != origin {
                return Err(Error::Response);
            }
            if !matches!(entry,Entry::Resolving{ticket,..} if ticket.upgrade().is_none()) {
                return Ok(None);
            }
        }
        self.forget(id);
        let ticket = Arc::new(());
        self.active.insert(
            id.into(),
            Entry::Resolving {
                origin: origin.into(),
                ticket: Arc::downgrade(&ticket),
            },
        );
        Ok(Some(Lookup {
            id: id.into(),
            ticket,
        }))
    }

    /// Accept the SDK's unwrapped metadata or null for an ordinary fork.
    /// Returns false for an obsolete lookup. A fork event or deletion
    /// always supersedes an outstanding read.
    ///
    /// # Errors
    /// Rejects a different parent. Drop a failed read to allow retry.
    pub fn finish(&mut self, read: Lookup, value: &Value) -> Result<bool, Error> {
        let Some(Entry::Resolving { origin, ticket }) = self.active.get(&read.id) else {
            return Ok(false);
        };
        if !ticket.ptr_eq(&Arc::downgrade(&read.ticket)) {
            return Ok(false);
        }
        let side = !value.is_null();
        if side && value["mainSessionID"] != origin.as_str() {
            return Err(Error::Response);
        }
        let origin = origin.clone();
        self.active.insert(read.id, Entry::Known { origin, side });
        Ok(true)
    }

    /// Consume a bounded HTTP reply. An older server's absent route
    /// (empty or text 404) is distinct from a missing session.
    ///
    /// # Errors
    /// Refuses application errors, malformed replies and conflicting IDs.
    pub fn response(&mut self, read: Lookup, reply: Response) -> Result<bool, Error> {
        if reply.status == 404 && reply.body.as_ref().is_none_or(Value::is_string) {
            return self.finish(read, &Value::Null);
        }
        self.finish(read, &data(reply)?)
    }

    fn record(&mut self, id: &str, origin: &str, side: bool) -> Result<(), Error> {
        if id == origin
            || self.active.get(id).is_some_and(|e| {
                e.origin() != origin || matches!(e,Entry::Known{side:prior,..} if *prior!=side)
            })
        {
            return Err(Error::Response);
        }
        self.forget(id);
        self.active.insert(
            id.into(),
            Entry::Known {
                origin: origin.into(),
                side,
            },
        );
        Ok(())
    }

    /// Seed the projection from already confirmed metadata.
    ///
    /// # Errors
    /// Refuses a conflicting parent or ordinary fork.
    pub fn remember(&mut self, meta: &Metadata) -> Result<(), Error> {
        self.record(meta.thread(), meta.main(), true)
    }

    /// Observe authorized, ordered durable events after deduplication.
    /// Unrelated events have no effect. Neither event grants permission
    /// to access the parent session.
    ///
    /// # Errors
    /// Rejects a malformed or conflicting fork event.
    pub fn observe(&mut self, event: &Value) -> Result<bool, Error> {
        let data = &event["data"];
        match event["type"].as_str() {
            Some("session.forked") => {
                let id = identifier(&data["sessionID"], "ses")?;
                let origin = identifier(&data["parentID"], "ses")?;
                let side = match &event["metadata"]["sideThread"] {
                    Value::Bool(value) => *value,
                    Value::Null => false,
                    _ => return Err(Error::Response),
                };
                self.record(id, origin, side)?;
            }
            Some("session.deleted") => {
                let id = identifier(&data["sessionID"], "ses")?;
                if self.deleted.iter().any(|(key, _)| key == id) {
                    return Ok(false);
                }
                let main = match self.active.remove(id) {
                    Some(Entry::Known { origin, side: true }) => Some(origin),
                    _ => None,
                };
                if self.deleted.len() == self.limit.get() {
                    self.deleted.pop_front();
                }
                self.deleted.push_back((id.into(), main));
            }
            _ => return Ok(false),
        }
        Ok(true)
    }

    /// Include the parent of a recent deletion for notification routing.
    #[must_use]
    pub fn parent(&self, id: &str) -> Option<&str> {
        match self.active.get(id) {
            Some(Entry::Known { origin, side: true }) => Some(origin),
            Some(_) => None,
            None => self.deleted.iter().find(|(key, _)| key == id)?.1.as_deref(),
        }
    }

    /// Match the native list after authorization. Explicit ID selection
    /// includes children and side threads. An unresolved fork can be
    /// displayed provisionally. Recompute when a lookup completes.
    #[must_use]
    pub fn listed(&self, info: &Value, exact: Option<&str>) -> bool {
        let Ok(id) = identifier(&info["id"], "ses") else {
            return false;
        };
        exact == Some(id) || info["parentID"].is_null() && self.parent(id).is_none()
    }

    /// Retire all state for an evicted session, including pending reads.
    pub fn forget(&mut self, id: &str) {
        self.active.remove(id);
        self.deleted.retain(|(key, _)| key != id);
    }
}
