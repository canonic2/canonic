//! Exclusive, in-memory conversations. The application supplies a trusted owner scope.
use crate::Error;
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::time::Instant;

/// Independent upstream identity, never constructed from a caller's identifier.
/// Keep it scoped to one account and conversation.
#[derive(Clone)]
pub struct Conversation(String);

impl Conversation {
    /// Generate a fresh RFC 4122 version 4 session identifier.
    ///
    /// # Errors
    /// Returns an error if the OS random source fails.
    pub fn new() -> Result<Self, Error> {
        let mut bytes = [0; 16];
        getrandom::fill(&mut bytes).map_err(|_| Error::Process)?;
        bytes[6] = (bytes[6] & 15) | 64;
        bytes[8] = (bytes[8] & 63) | 128;
        let id = format!("{:032x}", u128::from_be_bytes(bytes));
        Ok(Self(format!(
            "{}-{}-{}-{}-{}",
            &id[..8],
            &id[8..12],
            &id[12..16],
            &id[16..20],
            &id[20..]
        )))
    }

    /// The upstream session ID is independent of the client handle and alias.
    #[must_use]
    pub fn upstream_id(&self) -> &str {
        &self.0
    }
}

/// Select an existing opaque handle, reuse an owner-scoped alias or create a new chat.
#[derive(Default)]
pub enum Selection {
    #[default]
    New,
    Id(String),
    Alias(String),
}

#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum OpenError {
    #[error("conversation not found")]
    NotFound,
    #[error("conversation is in use")]
    Busy,
    #[error("conversation limit reached")]
    Capacity,
    #[error("cannot open conversation")]
    Unavailable,
}

struct Entry {
    owner: String,
    alias: Option<String>,
    state: Arc<State>,
}

/// Idle and capacity limits are chosen by the host. An active lease never expires.
pub struct Conversations {
    entries: Mutex<HashMap<String, Entry>>,
    idle: Duration,
    total: usize,
    per_owner: usize,
}

struct State {
    conversation: Conversation,
    last: Mutex<Instant>,
}

/// Holds exclusive use until dropped. Keep this alongside the running turn.
pub struct Lease {
    id: String,
    state: Arc<State>,
}

impl Lease {
    #[must_use]
    pub fn id(&self) -> &str {
        &self.id
    }
    #[must_use]
    pub fn conversation(&self) -> &Conversation {
        &self.state.conversation
    }
}
impl Drop for Lease {
    fn drop(&mut self) {
        *self
            .state
            .last
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Instant::now();
    }
}

impl Conversations {
    #[must_use]
    pub fn new(idle: Duration, total: usize, per_owner: usize) -> Self {
        Self {
            entries: Mutex::default(),
            idle,
            total,
            per_owner,
        }
    }
    fn prune(&self, entries: &mut HashMap<String, Entry>, now: Instant) {
        entries.retain(|_, entry| {
            Arc::strong_count(&entry.state) > 1
                || now.duration_since(
                    *entry
                        .state
                        .last
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner),
                ) < self.idle
        });
    }

    /// Reclaim idle conversations even if no new requests arrive.
    pub fn expire(&self) {
        self.prune(
            &mut self
                .entries
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
            Instant::now(),
        );
    }

    /// Open at most one active lease for a conversation. Scope owner to account and user.
    ///
    /// # Errors
    /// Rejects busy, unknown or foreign handles, exhausted limits and random source failures.
    pub fn open(&self, owner: &str, selection: Selection) -> Result<Lease, OpenError> {
        let mut entries = self.entries.lock().map_err(|_| OpenError::Unavailable)?;
        let now = Instant::now();
        self.prune(&mut entries, now);
        let (id, alias) = match selection {
            Selection::New => (None, None),
            Selection::Id(id) => (Some(id), None),
            Selection::Alias(alias) => (
                entries
                    .iter()
                    .find(|(_, e)| e.owner == owner && e.alias.as_ref() == Some(&alias))
                    .map(|(id, _)| id.clone()),
                Some(alias),
            ),
        };
        if let Some(id) = id {
            let entry = entries
                .get(&id)
                .filter(|e| e.owner == owner)
                .ok_or(OpenError::NotFound)?;
            if Arc::strong_count(&entry.state) > 1 {
                return Err(OpenError::Busy);
            }
            return Ok(Lease {
                id,
                state: entry.state.clone(),
            });
        }
        if entries.len() >= self.total
            || entries.values().filter(|e| e.owner == owner).count() >= self.per_owner
        {
            return Err(OpenError::Capacity);
        }
        let id = crate::random_id().map_err(|_| OpenError::Unavailable)?;
        if entries.contains_key(&id) {
            return Err(OpenError::Unavailable);
        }
        let state = Arc::new(State {
            conversation: Conversation::new().map_err(|_| OpenError::Unavailable)?,
            last: Mutex::new(now),
        });
        entries.insert(
            id.clone(),
            Entry {
                owner: owner.into(),
                alias,
                state: state.clone(),
            },
        );
        Ok(Lease { id, state })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scopes_and_limits_preserve_exclusive_use() {
        let pool = Conversations::new(Duration::from_secs(60), 2, 1);
        let choose = || Selection::Alias("chat".into());
        let first = pool.open("one", choose()).unwrap();
        let id = first.id().to_owned();
        assert!(matches!(pool.open("one", choose()), Err(OpenError::Busy)));
        assert!(matches!(
            pool.open("two", Selection::Id(id.clone())),
            Err(OpenError::NotFound)
        ));
        assert!(matches!(
            pool.open("one", Selection::New),
            Err(OpenError::Capacity)
        ));
        assert_ne!(pool.open("two", choose()).unwrap().id(), id);
        assert!(matches!(
            pool.open("three", Selection::New),
            Err(OpenError::Capacity)
        ));
        drop(first);
        assert_eq!(pool.open("one", choose()).unwrap().id(), id);
    }
    #[test]
    fn active_lease_is_pinned_until_drop() {
        let pool = Conversations::new(Duration::ZERO, 1, 1);
        let first = pool.open("one", Selection::New).unwrap();
        let id = first.id().to_owned();
        let held = Arc::downgrade(&first.state);
        pool.expire();
        assert!(matches!(
            pool.open("one", Selection::Id(id.clone())),
            Err(OpenError::Busy)
        ));
        drop(first);
        assert!(held.upgrade().is_some());
        pool.expire();
        assert!(held.upgrade().is_none());
        assert!(matches!(
            pool.open("one", Selection::Id(id)),
            Err(OpenError::NotFound)
        ));
    }
}
