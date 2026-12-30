//! Optional cooperating local processes in a host-selected private state root.
//! Only approved patterns are durable. Tickets and feedback remain local.
use super::{
    Choice, Context, Grants, Invalid, Queue, Rejection, Request, Review, Settlement, Ticket,
};
use crate::storage;
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};

/// One project's live queue. Use a distinct trusted root per principal.
/// The root and its ancestors must be protected against untrusted writes.
/// Keep it outside any checkout. On Windows the host supplies its ACL.
pub struct Durable<'a> {
    root: PathBuf,
    id: String,
    queue: Queue<'a>,
}

struct Record {
    _lock: storage::Lock,
    path: PathBuf,
    previous: Option<String>,
}

fn private(path: &Path) -> Result<(), Invalid> {
    let metadata = std::fs::symlink_metadata(path).map_err(|_| Invalid)?;
    if metadata.is_symlink() {
        return Err(Invalid);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if metadata.mode() & 0o077 != 0 || (metadata.is_file() && metadata.nlink() != 1) {
            return Err(Invalid);
        }
    }
    Ok(())
}

impl Record {
    fn publish(&self, grants: &Grants) -> Result<(), Invalid> {
        let text = serde_json::to_string(grants).map_err(|_| Invalid)?;
        storage::write(&self.path, &text, true, self.previous.as_deref()).map_err(|_| Invalid)
    }
}

impl<'a> Durable<'a> {
    /// Create a private directory if missing and load the selected project.
    ///
    /// # Errors
    /// Refuses relative or untrusted paths, invalid records, contention or I/O failure.
    pub fn open(root: &Path, project: &str) -> Result<Self, Invalid> {
        if !root.is_absolute()
            || root
                .components()
                .any(|part| part == std::path::Component::ParentDir)
        {
            return Err(Invalid);
        }
        let mut store = Self {
            root: root.to_owned(),
            id: format!(
                "opencode-grants-{}",
                storage::hex(&Sha256::digest(project.as_bytes()))
            ),
            queue: Queue::open(project, Grants::new(project)?)?,
        };
        storage::directory(root, true).map_err(|_| Invalid)?;
        store.sync()?;
        Ok(store)
    }

    fn sync(&mut self) -> Result<Record, Invalid> {
        private(&self.root)?;
        let guard = storage::lock(&self.root, &self.id).map_err(|_| Invalid)?;
        let path = self.root.join(format!("{}.json", self.id));
        let previous = storage::read(&path).map_err(|_| Invalid)?;
        let project = &self.queue.grants.project;
        let grants = if let Some(text) = &previous {
            private(&path)?;
            serde_json::from_str(text).map_err(|_| Invalid)?
        } else {
            Grants::new(project)?
        };
        grants.validate(project)?;
        self.queue.grants = grants;
        Ok(Record {
            _lock: guard,
            path,
            previous,
        })
    }

    /// Inspect the latest trusted record without transferring pending requests.
    ///
    /// # Errors
    /// Refuses unreadable, invalid or busy state.
    pub fn grants(&mut self) -> Result<Grants, Invalid> {
        let _record = self.sync()?;
        Ok(self.queue.grants.clone())
    }

    /// Reload approvals under the project lock, then apply the current policy.
    /// Release the lock before the caller waits for a decision or runs a tool.
    ///
    /// # Errors
    /// Refuses unavailable state or invalid requests.
    pub fn review(
        &mut self,
        context: &Context<'_>,
        request: Request<'a>,
    ) -> Result<Review, Invalid> {
        let _record = self.sync()?;
        self.queue.review(context, request)
    }

    #[must_use]
    pub fn pending(&self, ticket: &Ticket) -> Option<&Request<'a>> {
        self.queue.pending(ticket)
    }

    pub fn withdraw(&mut self, ticket: &Ticket) -> bool {
        self.queue.withdraw(ticket)
    }

    /// # Errors
    /// Refuses a foreign or stale ticket. Rejection needs no disk access.
    pub fn reject<'b>(
        &mut self,
        ticket: &Ticket,
        feedback: Option<&'b str>,
    ) -> Result<Rejection<'b>, Invalid> {
        self.queue.reject(ticket, feedback)
    }

    /// Reload and recheck before granting. On an uncertain write, reconcile
    /// with `grants` before deciding how to proceed. Never retry the operation.
    ///
    /// # Errors
    /// Refuses stale tickets, failed rechecks and unavailable storage.
    pub fn reply(
        &mut self,
        context: &Context<'_>,
        ticket: &Ticket,
        choice: Choice,
    ) -> Result<Settlement, Invalid> {
        if matches!(choice, Choice::Reject) {
            return Ok(self.reject(ticket, None)?.settlement);
        }
        let record = self.sync()?;
        self.queue
            .reply(context, ticket, choice, |_, next| record.publish(next))
    }

    /// Remove one saved pattern. Pending requests still need an explicit reply.
    ///
    /// # Errors
    /// Returns an error on a failed read, lock or publication.
    pub fn revoke(&mut self, action: &str, pattern: &str) -> Result<bool, Invalid> {
        let record = self.sync()?;
        let mut next = self.queue.grants.clone();
        if !next.revoke(action, pattern) {
            return Ok(false);
        }
        record.publish(&next)?;
        self.queue.grants = next;
        Ok(true)
    }
}
