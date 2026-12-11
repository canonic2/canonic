//! The journal's FIFO writer. Commits queue their encoded entries in the
//! order the store applied them, which is the order of its lock. The first
//! committer that waits flushes every queued entry with one append and one
//! flush, outside the store's lock; entries queued meanwhile join the next
//! flush. Each waiter returns once its entry is durable, in queue order, and
//! readers see the newest durable version. A failed flush fails every entry
//! it held and every later one: the writer is poisoned, as memory then holds
//! changes the journal may lack.

use super::{Error, Result, Version, Versions, records_dir::Directory};
use std::{
    path::PathBuf,
    sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError},
};

pub(crate) struct Writer {
    journal: PathBuf,
    directory: Option<Directory>,
    versions: Versions,
    queue: Mutex<Queue>,
    flushed: Condvar,
    /// Runs before each flush writes, so tests can hold one open.
    #[cfg(test)]
    pub(super) before_flush: Mutex<Option<Box<dyn FnMut() + Send>>>,
    #[cfg(test)]
    pub(super) before_checkpoint: Mutex<Option<Box<dyn FnOnce() + Send>>>,
}

#[derive(Debug, Default)]
struct Queue {
    /// Entries queued and not yet taken by a flush.
    bytes: Vec<u8>,
    /// The version as of the newest queued entry.
    version: Option<Version>,
    /// Ticket of the newest queued entry.
    queued: u64,
    /// Ticket of the newest durable entry.
    durable: u64,
    flushing: bool,
    failed: Option<Error>,
    /// Flushes written, for tests that check grouping.
    flushes: u64,
}

impl Writer {
    pub(super) fn new(
        journal: PathBuf,
        versions: Versions,
        directory: Option<Directory>,
    ) -> Arc<Self> {
        Arc::new(Self {
            journal,
            directory,
            versions,
            queue: Mutex::new(Queue::default()),
            flushed: Condvar::new(),
            #[cfg(test)]
            before_flush: Mutex::new(None),
            #[cfg(test)]
            before_checkpoint: Mutex::new(None),
        })
    }

    pub(super) fn records(&self) -> Result<&Directory> {
        self.directory
            .as_ref()
            .ok_or_else(|| Error::new("read_only", "inspection cannot write registry records"))
    }

    /// Replaces the journal under the flush slot. If the rename succeeded
    /// but its sync failed, refuse appends until reopening verifies the chain.
    pub(super) fn replace_checkpoint(
        &self,
        bytes: &[u8],
        sync: impl FnOnce(&Directory) -> Result<()>,
    ) -> Result<()> {
        if let Some(error) = self.failed() {
            return Err(error);
        }
        let records = self.records()?;
        records.replace(&self.journal, bytes)?;
        sync(records).inspect_err(|error| {
            self.mark_failed(&mut self.queue(), error);
        })
    }

    fn mark_failed(&self, queue: &mut Queue, error: &Error) {
        queue.failed = Some(Error::new(
            "recovery_required",
            format!("a durable write failed; restart and inspect the journal: {error}"),
        ));
        self.versions.publish_poisoned();
    }

    #[cfg(test)]
    pub(super) fn pause_checkpoint(&self) {
        if let Some(pause) = self.before_checkpoint.lock().unwrap().take() {
            pause();
        }
    }

    fn queue(&self) -> MutexGuard<'_, Queue> {
        self.queue.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Queues one encoded entry, after every entry queued before it, with
    /// the version it commits. Returns its ticket and whether every earlier
    /// entry is already durable.
    pub(super) fn push(&self, entry: &[u8], version: Version) -> (u64, bool) {
        let mut queue = self.queue();
        let alone = queue.durable == queue.queued && !queue.flushing;
        queue.bytes.extend_from_slice(entry);
        queue.version = Some(version);
        queue.queued += 1;
        (queue.queued, alone)
    }

    /// The first failure of a flush, which poisons this writer.
    pub(super) fn failed(&self) -> Option<Error> {
        self.queue().failed.clone()
    }

    /// Whether every queued entry is durable and no flush is running: the
    /// store's memory then equals the journal.
    pub(super) fn idle(&self) -> bool {
        let queue = self.queue();
        queue.durable == queue.queued && !queue.flushing
    }

    /// Runs `swap` with no flush running and none starting until it returns,
    /// so the journal file can be replaced without losing an append. The
    /// swap holds the flush slot, not the queue: commits keep queueing
    /// meanwhile, and the next flush appends them to the replaced journal.
    pub(super) fn quiesced<T>(&self, swap: impl FnOnce() -> T) -> T {
        struct Slot<'a>(&'a Writer);
        impl Drop for Slot<'_> {
            fn drop(&mut self) {
                self.0.queue().flushing = false;
                self.0.flushed.notify_all();
            }
        }
        let mut queue = self.queue();
        while queue.flushing {
            queue = self
                .flushed
                .wait(queue)
                .unwrap_or_else(PoisonError::into_inner);
        }
        queue.flushing = true;
        drop(queue);
        let _slot = Slot(self);
        swap()
    }

    #[cfg(test)]
    #[cfg(unix)]
    pub(super) fn flushes(&self) -> u64 {
        self.queue().flushes
    }

    #[cfg(test)]
    #[cfg(unix)]
    pub(super) fn flushing(&self) -> bool {
        self.queue().flushing
    }

    /// Returns once entry `ticket` is durable, flushing everything queued
    /// when no other waiter is.
    pub(super) fn wait(&self, ticket: u64) -> Result<()> {
        let mut queue = self.queue();
        loop {
            if queue.durable >= ticket {
                return Ok(());
            }
            if let Some(error) = &queue.failed {
                return Err(error.clone());
            }
            if queue.flushing {
                queue = self
                    .flushed
                    .wait(queue)
                    .unwrap_or_else(PoisonError::into_inner);
                continue;
            }
            let bytes = std::mem::take(&mut queue.bytes);
            let version = queue.version.take();
            let last = queue.queued;
            queue.flushing = true;
            drop(queue);
            let written = self.append(&bytes);
            queue = self.queue();
            queue.flushing = false;
            queue.flushes += 1;
            match written {
                Ok(()) => {
                    queue.durable = last;
                    if let Some(version) = version {
                        self.versions.publish(version);
                    }
                }
                Err(error) => self.mark_failed(&mut queue, &error),
            }
            self.flushed.notify_all();
        }
    }

    fn append(&self, bytes: &[u8]) -> Result<()> {
        #[cfg(test)]
        if let Some(hook) = self
            .before_flush
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .as_mut()
        {
            hook();
        }
        let _traced = crate::interface::trace::span("state.flush");
        self.records()?.append(&self.journal, bytes)
    }
}

/// A commit whose entry may not be durable yet. Wait for it, after releasing
/// the store, before carrying out any effect the commit authorizes. Dropping
/// it waits too, so no path leaves a commit unawaited.
#[must_use = "wait for the commit to be durable before carrying out its effects"]
pub(crate) struct Pending {
    writer: Option<Arc<Writer>>,
    ticket: u64,
}

impl Pending {
    #[cfg(unix)]
    pub(crate) fn queued(&self) -> bool {
        self.writer.is_some()
    }

    /// A commit that appended nothing, as for a change that changed nothing.
    pub(super) fn none() -> Self {
        Self {
            writer: None,
            ticket: 0,
        }
    }

    pub(super) fn of(writer: &Arc<Writer>, ticket: u64) -> Self {
        Self {
            writer: Some(Arc::clone(writer)),
            ticket,
        }
    }

    /// Returns once the commit is durable; its error when the flush failed.
    pub(crate) fn wait(mut self) -> Result<()> {
        match self.writer.take() {
            Some(writer) => writer.wait(self.ticket),
            None => Ok(()),
        }
    }
}

impl Drop for Pending {
    fn drop(&mut self) {
        if let Some(writer) = self.writer.take()
            && let Err(error) = writer.wait(self.ticket)
        {
            eprintln!("hub manager: an unawaited commit failed: {error}");
        }
    }
}
