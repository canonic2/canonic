//! In-memory guest review for one thread. Authenticate the browser and
//! check sharing policy on the host. Never send these handles over the wire.
//! Use the same monotonic clock for all operations, including expiry timers.
mod message;
pub use message::{File, Limits, Message};

use super::{Draft, Entry, Role, Thread};
use serde_json::Value;
use std::{collections::BTreeMap, time::Instant};

#[derive(Clone, Copy, PartialEq, Eq, Debug, thiserror::Error)]
pub enum Error {
    #[error("Guest sharing is unavailable")]
    Unavailable,
    #[error("Guest message is invalid or exceeds a limit")]
    Limit,
    #[error("Guest review is no longer current")]
    Stale,
    #[error("Could not read a guest attachment")]
    Read,
}

/// Keep the link identity on the host. Replace or withdraw only this link.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Link([u8; 16]);

/// Return access to the same authenticated browser only. Never serialize
/// or derive an identity from the guest's request fields.
#[derive(Clone, Copy)]
pub struct Browser(Link);

/// Identifies the exact immutable message the host reviewed.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Request(Link, u64);

pub struct Status {
    pub link: Link,
    pub expires: Instant,
    pub claimed: bool,
    pub paused: bool,
    pub pending: usize,
    pub file_bytes: usize,
}

pub(super) struct Share {
    status: Status,
    limits: Limits,
    next: u64,
    requests: BTreeMap<Request, Message>,
}

impl Share {
    pub(super) fn has_requests(&self) -> bool {
        !self.requests.is_empty()
    }

    fn open(&self, link: Link) -> Result<(), Error> {
        if self.status.link != link || self.status.paused {
            return Err(Error::Unavailable);
        }
        Ok(())
    }

    fn withdraw(&mut self, id: Request) -> Result<Message, Error> {
        let message = self.requests.remove(&id).ok_or(Error::Stale)?;
        self.status.file_bytes -= message.file_bytes();
        self.status.pending = self.requests.len();
        Ok(message)
    }
}

impl<S> Thread<S> {
    /// Issue a new invitation. Success ends the old link and drops all
    /// unreviewed input. Neither the link nor its input enters a journal.
    ///
    /// # Errors
    /// Rejects archived threads, invalid limits and identity failures.
    pub fn invite_guest(&mut self, limits: Limits, now: Instant) -> Result<Link, Error> {
        let expires = now.checked_add(limits.lifetime).ok_or(Error::Limit)?;
        if expires <= now || limits.pending == 0 {
            return Err(Error::Limit);
        }
        if self.archive.is_some() {
            return Err(Error::Unavailable);
        }
        let mut id = [0; 16];
        getrandom::fill(&mut id).map_err(|_| Error::Unavailable)?;
        let link = Link(id);
        self.guest = Some(Box::new(Share {
            status: Status {
                link,
                expires,
                claimed: false,
                paused: false,
                pending: 0,
                file_bytes: 0,
            },
            limits,
            next: 0,
            requests: BTreeMap::new(),
        }));
        Ok(link)
    }

    fn sharing(&mut self, now: Instant) -> Result<&mut Share, Error> {
        if self.guest.as_ref().is_some_and(|s| now >= s.status.expires) {
            self.guest = None;
        }
        self.guest.as_deref_mut().ok_or(Error::Unavailable)
    }

    /// Call also on the expiry timer so an idle thread releases attachments.
    pub fn guest_status(&mut self, now: Instant) -> Option<&Status> {
        self.sharing(now).ok().map(|s| &s.status)
    }

    /// End a specific link immediately, including on host unlink.
    pub fn revoke_guest(&mut self, link: Link) -> bool {
        self.guest.take_if(|s| s.status.link == link).is_some()
    }

    /// Pause and resume without changing the current claim or deadline.
    ///
    /// # Errors
    /// Refuses a stale or expired link.
    pub fn pause_guest(&mut self, link: Link, paused: bool, now: Instant) -> Result<(), Error> {
        let share = self.sharing(now)?;
        if share.status.link != link {
            return Err(Error::Stale);
        }
        share.status.paused = paused;
        Ok(())
    }

    /// Claim once after authenticating an invitation. Keep the resulting
    /// handle bound to that browser on the server across reconnects.
    ///
    /// # Errors
    /// Refuses another claim or an inactive or foreign link.
    pub fn claim_guest(&mut self, link: Link, now: Instant) -> Result<Browser, Error> {
        let share = self.sharing(now)?;
        share.open(link)?;
        if share.status.claimed {
            return Err(Error::Unavailable);
        }
        share.status.claimed = true;
        Ok(Browser(link))
    }

    /// Read settled and active entries from the indicated turn (inclusive).
    /// Only expose host-approved text after redaction. No checkpoints,
    /// pending requests, summaries or provider controls are included.
    ///
    /// # Errors
    /// Refuses a foreign, revoked, paused or expired browser.
    pub fn guest_entries(
        &mut self,
        browser: Browser,
        from: u64,
        now: Instant,
    ) -> Result<impl Iterator<Item = (u64, &Entry)>, Error> {
        self.sharing(now)?.open(browser.0)?;
        let start = self.history.partition_point(|r| r.id < from);
        Ok(self.history[start..]
            .iter()
            .chain(self.active.iter().map(|a| &a.record))
            .filter(move |r| r.id >= from)
            .flat_map(|r| {
                r.messages
                    .iter()
                    .filter(|entry| !matches!(entry.role, Role::Summary))
                    .map(move |entry| (r.id, entry))
            }))
    }

    /// Stage a message for the owner. Count actual bytes and leave the
    /// ordinary queue and current turn unchanged.
    ///
    /// # Errors
    /// Refuses inactive browsers, invalid messages and exhausted budgets.
    pub fn submit_guest(
        &mut self,
        browser: Browser,
        message: Message,
        now: Instant,
    ) -> Result<Request, Error> {
        let share = self.sharing(now)?;
        share.open(browser.0)?;
        let size = message.validate(share.limits)?;
        let total = share
            .status
            .file_bytes
            .checked_add(size)
            .ok_or(Error::Limit)?;
        if total > share.limits.pending_bytes || share.requests.len() >= share.limits.pending {
            return Err(Error::Limit);
        }
        share.next = share.next.checked_add(1).ok_or(Error::Limit)?;
        let id = Request(browser.0, share.next);
        share.requests.insert(id, message);
        share.status.file_bytes = total;
        share.status.pending = share.requests.len();
        Ok(id)
    }

    /// Owner-only view. Show the full message and verify actual file data
    /// before approving any attachment or making a delivery decision.
    pub fn guest_requests(&mut self, now: Instant) -> impl Iterator<Item = (Request, &Message)> {
        self.sharing(now)
            .into_iter()
            .flat_map(|share| share.requests.iter().map(|(id, m)| (*id, m)))
    }

    /// Discard one pending message and release its file contents.
    ///
    /// # Errors
    /// Refuses missing or stale requests.
    pub fn dismiss_guest(&mut self, id: Request, now: Instant) -> Result<(), Error> {
        self.sharing(now)?.withdraw(id)?;
        Ok(())
    }

    /// Owner approval queues one ordinary draft with the exact reviewed
    /// text. Supply one host-created attachment per file, in review order.
    /// Clean up any staged host data on error. Dispatch separately with
    /// current permissions.
    ///
    /// # Errors
    /// Refuses stale or repeated decisions, missing attachments and pauses.
    pub fn approve_guest(
        &mut self,
        id: Request,
        attachments: Vec<Value>,
        now: Instant,
    ) -> Result<(), Error> {
        let share = self.sharing(now)?;
        share.open(id.0)?;
        let message = share.requests.get(&id).ok_or(Error::Stale)?;
        if attachments.len() != message.files.len() {
            return Err(Error::Limit);
        }
        let message = share.withdraw(id)?;
        self.queue.push_back(Draft {
            text: message.text.into(),
            attachments,
        });
        Ok(())
    }
}
