//! Atomic multi-space synchronization over any host transport.
use super::{Content, Error, Page, Progress, Replica, check};
use serde_json::{Value, json};

/// A bounded read in progress. Drop it on a failed request. The original
/// replicas change together only after the final page has been accepted.
#[must_use]
pub struct Sync<'a> {
    replicas: &'a mut [Replica],
    staged: Vec<Replica>,
    progress: Vec<Progress>,
    pending: Vec<usize>,
    remaining: usize,
    pub(super) input: Value,
}

impl<'a> Sync<'a> {
    /// Start a read with an explicit round-trip budget.
    ///
    /// # Errors
    /// Rejects duplicate spaces, an invalid replica count or a zero budget.
    pub fn begin(replicas: &'a mut [Replica], max_requests: usize) -> Result<Self, Error> {
        check(replicas)?;
        if max_requests == 0 {
            return Err(Error::Parameters);
        }
        let mut staged = replicas.to_vec();
        for state in &mut staged {
            state.stream = None;
        }
        let progress = (0..staged.len()).map(|_| Progress::default()).collect();
        Self {
            replicas,
            staged,
            progress,
            pending: Vec::new(),
            remaining: max_requests,
            input: Value::Null,
        }
        .prepare()
    }
    fn prepare(mut self) -> Result<Self, Error> {
        self.remaining = self.remaining.checked_sub(1).ok_or(Error::Response)?;
        let mut spaces = Vec::new();
        self.pending.clear();
        for (index, progress) in self.progress.iter_mut().enumerate() {
            if !progress.finished {
                self.pending.push(index);
                spaces.push(progress.request(&self.staged[index]));
            }
        }
        self.input = json!({"spaces":spaces});
        Ok(self)
    }
    /// Arguments for the next `experimental.space.sync` call.
    #[must_use]
    pub fn input(&self) -> &Value {
        &self.input
    }

    /// Accept a single response and return the next read, if any. Resume
    /// subscriptions from the committed checkpoints after `Ok(None)`.
    ///
    /// # Errors
    /// Rejects mismatched pages, repeated continuations, backwards
    /// revisions within one epoch and exhaustion of the request budget.
    pub fn accept(mut self, mut result: Value) -> Result<Option<Self>, Error> {
        let pages: Vec<Page> =
            serde_json::from_value(result["pages"].take()).map_err(|_| Error::Response)?;
        if pages.is_empty() || pages.len() > self.pending.len() {
            return Err(Error::Response);
        }
        let mut keys = 0;
        for (page, i) in pages.into_iter().zip(self.pending.iter().copied()) {
            keys += page.entries.len()
                + match &page.content {
                    Content::Delta { deleted } => deleted.len(),
                    Content::Snapshot => 0,
                };
            if keys > 500 {
                return Err(Error::Response);
            }
            self.progress[i].apply(&mut self.staged[i], page)?;
        }
        if self.progress.iter().all(|s| s.finished) {
            for (target, done) in self.replicas.iter().zip(&self.staged) {
                if let (Some(before), Some(after)) = (&target.saved, &done.saved)
                    && before.epoch == after.epoch
                    && before.revision > after.revision
                {
                    return Err(Error::Response);
                }
            }
            for (target, done) in self.replicas.iter_mut().zip(self.staged) {
                *target = done;
            }
            return Ok(None);
        }
        self.prepare().map(Some)
    }
}
