//! One owned execution permit. Effects start only after the record is visible.

use super::{Record, RpcError, Snapshot, State, Store, TaskId, fault, now, rpc};
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread::{self, JoinHandle},
    time::Instant,
};

/// A single execution slot. Move it to your own executor or call [`Self::spawn`].
/// Dropping an unsettled job fails the operation without replaying its effects.
#[must_use]
pub struct Job {
    store: Store,
    initial: Arc<Record>,
    stop: Arc<AtomicBool>,
    started: Instant,
    settled: bool,
}

impl Job {
    pub(super) fn new(store: Store, initial: Arc<Record>, stop: Arc<AtomicBool>) -> Self {
        Self {
            store,
            initial,
            stop,
            started: Instant::now(),
            settled: false,
        }
    }

    /// Stable task identity.
    #[must_use]
    pub fn id(&self) -> &TaskId {
        self.initial.snapshot.metadata().id()
    }

    /// Snapshot captured before this execution started.
    #[must_use]
    pub fn initial(&self) -> &Snapshot {
        &self.initial.snapshot
    }

    /// Name of the catalog tool that created the task.
    #[must_use]
    pub fn producer(&self) -> &str {
        &self.initial.producer
    }

    /// Application resume data, independent of the current request's authority.
    #[must_use]
    pub fn data(&self) -> &serde_json::Value {
        &self.initial.data
    }

    fn timed_out(&self) -> bool {
        self.store.0.policy.execution_timeout.is_some_and(|limit| {
            self.initial.elapsed.saturating_add(self.started.elapsed()) >= limit
        })
    }

    /// Check before effects and between bounded units of work. A true value
    /// requests cooperative exit for cancellation, timeout or expiry.
    #[must_use]
    pub fn stop_requested(&self) -> bool {
        self.stop.load(Ordering::Acquire)
            || self.timed_out()
            || !now().is_ok_and(|clock| self.initial().ensure_live(&clock).is_ok())
    }

    /// Runs one admitted job on a dedicated thread within the store's
    /// execution limit. Keep the handle to observe settlement and join on exit.
    ///
    /// # Errors
    /// Reports thread startup failures. The join result carries settlement errors.
    pub fn spawn(
        self,
        run: impl FnOnce(&Self) -> State + Send + 'static,
    ) -> std::io::Result<JoinHandle<Result<Snapshot, RpcError>>> {
        thread::Builder::new()
            .name("mcp-task".into())
            .spawn(move || {
                let state = if self.stop_requested() {
                    State::Cancelled
                } else {
                    run(&self)
                };
                self.finish(state)
            })
    }

    /// Settles this step with a terminal result or new questions. Invalid
    /// output, repeated keys and execution timeout become failed snapshots.
    ///
    /// # Errors
    /// Refuses late publication after expiry or a storage failure.
    pub fn finish(mut self, state: State) -> Result<Snapshot, RpcError> {
        let result = self.settle(state);
        self.settled = true;
        result
    }

    fn settle(&self, state: State) -> Result<Snapshot, RpcError> {
        let _transaction = self.store.writer()?;
        let result = self.publish(state);
        let mut index = self.store.index()?;
        index.running.remove(self.id().as_str());
        if result
            .as_ref()
            .is_err_and(|error| error.code == rpc::INTERNAL_ERROR)
        {
            index.stop();
        }
        result
    }

    fn publish(&self, state: State) -> Result<Snapshot, RpcError> {
        let observed = now()?;
        let updated = self.initial.snapshot.metadata().updated_at();
        // A regressed wall clock cannot authorize success or roll metadata
        // back. Settle only this job at its last known timestamp.
        let clock = observed.clone().max(updated.clone());
        let previous = self.store.record(&self.initial.owner, self.id(), &clock)?;
        let candidate = if observed < *updated {
            previous.successor(interrupted(), &clock)
        } else if previous.cancelled {
            previous.successor(State::Cancelled, &clock)
        } else if self.timed_out() {
            previous.successor(
                State::Failed(RpcError::new(
                    rpc::DEADLINE_EXCEEDED,
                    "Task execution timed out",
                )),
                &clock,
            )
        } else if matches!(state, State::Working) {
            Err(fault())
        } else {
            previous.successor(state, &clock).and_then(|mut record| {
                record.issue(&self.store.0.policy)?;
                record.check_output(&self.store.0.catalog)?;
                Ok(record)
            })
        };
        let mut next = candidate.or_else(|_| {
            previous.successor(
                State::Failed(RpcError::new(
                    rpc::INTERNAL_ERROR,
                    "Invalid task result or input round",
                )),
                &clock,
            )
        })?;
        next.elapsed = previous.elapsed.saturating_add(self.started.elapsed());
        let snapshot = next.snapshot.clone();
        self.store.save(next)?;
        Ok(snapshot)
    }
}

impl Drop for Job {
    fn drop(&mut self) {
        if !self.settled {
            let _ = self.settle(interrupted());
        }
    }
}

pub(super) fn interrupted() -> State {
    State::Failed(RpcError::new(
        rpc::INTERNAL_ERROR,
        "Execution interrupted. Effects may have occurred. Work was not replayed.",
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::jobs::{Metadata, Timestamp, tests::fixture};
    use std::time::Duration;

    #[test]
    fn active_time_and_clock_regression_do_not_allow_late_success() {
        let (store, context) = fixture();
        let mut job = store.create("alice", &context, 60_000).expect("reserve");
        job.started -= Duration::from_secs(31);
        assert!(job.stop_requested());
        assert_eq!(
            job.finish(State::Cancelled).expect("timeout").status(),
            "failed"
        );

        let (store, context) = fixture();
        let mut job = store.create("alice", &context, 60_000).expect("reserve");
        let id = job.id().clone();
        let later = Timestamp::from_unix_millis(253_402_300_700_000).expect("future");
        let metadata = Metadata::new(id.clone(), later.clone(), 60_000).expect("metadata");
        // The wall clock has moved behind the last committed version.
        Arc::make_mut(&mut job.initial).snapshot =
            Snapshot::new(metadata, State::Working).expect("working");
        store
            .index()
            .expect("table")
            .records
            .insert(id.as_str().into(), job.initial.clone());
        let result = job.finish(State::Cancelled).expect("interrupted");
        assert_eq!(result.status(), "failed");
        assert!(store.record("alice", &id, &later).is_ok());
    }
}
