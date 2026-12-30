//! Bounded background refresh of an authorized thread's private resume page.
//! The host owns connection state, reader counts, policy and the HTTP read.
//! Do not start a subscription or store provider credentials in the page.

use crate::dispatch::{
    Binding,
    workflow::shared::{Entries, Shared},
};
use crate::{Error, Result, storage};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::sync::{Arc, Weak};

/// Treat sequence and event log identity as one replay cursor. A known
/// change of log can reset the sequence, for example after a restore.
#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Cursor {
    pub sequence: u64,
    pub event_log: Option<String>,
}

/// One host-approved bounded response. Include pagination and any gaps
/// in `history`, even when this page covers the entire thread.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Page {
    pub thread: String,
    pub cursor: Cursor,
    pub projection: Value,
    pub history: Value,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Stored {
    generation: [u8; 16],
    page: Option<Page>,
}

/// Keep this state in sync with the host's current reader count and saves.
/// Use `Expanded` if replacing the retained view would discard older turns.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum View {
    Reading,
    Saving,
    Closed,
    Expanded,
}

/// Only `Fetch` requests I/O. Recheck after the last reader finishes
/// saving. Dropping a fetch permit releases the pending read.
pub enum Action {
    Skip,
    WaitForSave,
    Fetch(Load),
}

pub struct Load(Arc<()>);

/// One handle per authorized scope on this client. Other clients can
/// open the same thread through independent connections.
pub struct Cache {
    key: String,
    thread: String,
    generation: Option<[u8; 16]>,
    limit: u64,
    view: View,
    pending: Weak<()>,
    retained: Option<Page>,
}

fn invalid() -> Error {
    Error::invalid("Invalid offline thread page or scope")
}

fn stale() -> Error {
    Error::Conflict("Offline thread changed".into())
}

fn valid(id: &str) -> bool {
    !id.trim().is_empty() && id.len() <= 1024 && !id.contains(char::is_control)
}

impl Page {
    fn check(&self, thread: &str, limit: u64) -> Result<()> {
        if self.thread != thread
            || self
                .cursor
                .event_log
                .as_deref()
                .is_some_and(|id| !valid(id))
            || !self.projection.is_object()
            || !self.history.is_object()
            || serde_json::to_vec(self).map_err(|_| invalid())?.len() as u64 > limit
        {
            return Err(invalid());
        }
        Ok(())
    }
}

impl Cache {
    /// Open only after authorizing this exact binding and thread. Use one
    /// private workflow root per tenant. Limit the response at transport
    /// level too, before decoding JSON.
    ///
    /// # Errors
    /// Rejects invalid scopes, invalid or oversized data and store failures.
    pub fn open(store: &mut Shared, binding: &Binding, thread: &str, limit: u64) -> Result<Self> {
        if ![
            thread,
            &binding.agent,
            &binding.environment,
            &binding.workspace,
            &binding.account,
        ]
        .into_iter()
        .all(valid)
            || limit == 0
            || limit > storage::LIMIT
        {
            return Err(invalid());
        }
        let identity = json!([
            binding.environment,
            binding.workspace,
            binding.agent,
            binding.account,
            thread
        ]);
        let digest = storage::hex(&Sha256::digest(identity.to_string().as_bytes()));
        let key = format!("agent-kit/resume/v1/{digest}");
        let stored = store.transaction(|db| {
            if let Some(row) = db.get::<Stored>(&key)? {
                if let Some(page) = &row.page {
                    page.check(thread, limit)?;
                }
                return Ok(row);
            }
            let mut generation = [0; 16];
            getrandom::fill(&mut generation).map_err(|_| invalid())?;
            let row = Stored {
                generation,
                page: None,
            };
            db.set(&key, &serde_json::to_value(&row).map_err(|_| invalid())?)?;
            Ok(row)
        })?;
        Ok(Self {
            key,
            thread: thread.to_owned(),
            generation: Some(stored.generation),
            limit,
            view: View::Closed,
            pending: Weak::new(),
            retained: stored.page,
        })
    }

    /// Notify the cache before attaching a reader or starting a close save.
    /// A reader arriving during a fetch invalidates that fetch.
    pub fn set_view(&mut self, view: View) {
        if view != self.view {
            self.pending = Weak::new();
            self.view = view;
        }
    }

    /// An expanded reader keeps its own wider view until it closes. Do
    /// not offer a narrower replacement while it is retained.
    #[must_use]
    pub fn retained(&self) -> Option<&Page> {
        if self.view == View::Expanded {
            None
        } else {
            self.retained.as_ref()
        }
    }

    /// Use after completion while away, including immediately after leaving.
    /// Require explicit support for bounded thread snapshot pagination.
    #[must_use]
    pub fn background(&mut self, pagination: bool) -> Action {
        if self.generation.is_none()
            || !pagination
            || self.view == View::Reading
            || self.pending.upgrade().is_some()
        {
            return Action::Skip;
        }
        if self.view == View::Saving {
            return Action::WaitForSave;
        }
        let token = Arc::new(());
        self.pending = Arc::downgrade(&token);
        Action::Fetch(Load(token))
    }

    /// Finish the exact authorized request. The retained view follows
    /// the committed winner, including a newer page from another client.
    ///
    /// # Errors
    /// Rejects stale requests, deletion, invalid data and failed writes.
    pub fn finish(&mut self, store: &mut Shared, load: Load, page: Page) -> Result<()> {
        if !self
            .pending
            .upgrade()
            .is_some_and(|token| Arc::ptr_eq(&token, &load.0))
        {
            return Err(stale());
        }
        drop(load);
        self.commit(store, page)
    }

    /// Commit the last reader's bounded page before admitting a waiting
    /// background read. On failure retain the saving state for retry.
    ///
    /// # Errors
    /// Rejects a missing save, deletion, invalid data and failed writes.
    pub fn save(&mut self, store: &mut Shared, page: Page) -> Result<()> {
        if self.view != View::Saving {
            return Err(stale());
        }
        self.commit(store, page)?;
        self.set_view(View::Closed);
        Ok(())
    }

    fn row(&self, db: &Entries<'_>) -> Result<Option<Stored>> {
        Ok(db
            .get::<Stored>(&self.key)?
            .filter(|row| Some(row.generation) == self.generation))
    }

    fn commit(&mut self, store: &mut Shared, page: Page) -> Result<()> {
        page.check(&self.thread, self.limit)?;
        let committed = store.transaction(|db| {
            let Some(mut row) = self.row(db)? else {
                return Ok(None);
            };
            if let Some(saved) = &row.page {
                saved.check(&self.thread, self.limit)?;
                if !self.newer(&page.cursor, &saved.cursor) {
                    return Ok(row.page);
                }
            }
            row.page = Some(page);
            db.set(
                &self.key,
                &serde_json::to_value(&row).map_err(|_| invalid())?,
            )?;
            Ok(row.page)
        })?;
        self.retained = committed;
        if self.retained.is_none() {
            self.generation = None;
            return Err(stale());
        }
        Ok(())
    }

    fn newer(&self, incoming: &Cursor, saved: &Cursor) -> bool {
        match (&incoming.event_log, &saved.event_log) {
            (Some(next), Some(previous)) if next != previous => {
                // Another client may have moved to a different log since this
                // handle was opened. Never replace its copy on a late reply.
                self.retained
                    .as_ref()
                    .is_some_and(|page| &page.cursor == saved)
            }
            (None, Some(_)) => false,
            _ => incoming.sequence > saved.sequence,
        }
    }

    /// Remove only this generation. A pending request on another handle
    /// can no longer recreate the page, even after a new open.
    ///
    /// # Errors
    /// Rejects a stale handle or failed transaction.
    pub fn delete(self, store: &mut Shared) -> Result<()> {
        store.transaction(|db| {
            self.row(db)?.ok_or_else(stale)?;
            db.delete(&self.key)?;
            Ok(())
        })
    }
}
