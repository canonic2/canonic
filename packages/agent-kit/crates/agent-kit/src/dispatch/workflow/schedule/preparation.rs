//! A one-time task can reserve another attempt at preparing its workspace.
//! No other step can repeat on this clock.
use super::super::{
    Definition, Kind, Result, Run, Start, Status, Store, Trigger, Value, conflict, identity, valid,
};
use serde::{Deserialize, Serialize};

/// All durations are in the scheduler's clock, in milliseconds.
#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Backoff {
    pub initial_ms: u64,
    pub maximum_ms: u64,
    /// No new slot is created at or beyond this age of the run.
    pub window_ms: u64,
}

impl Backoff {
    /// Double from one minute to one hour for the first day.
    pub const T3: Self = Self {
        initial_ms: 60_000,
        maximum_ms: 3_600_000,
        window_ms: 86_400_000,
    };
}

/// A single occurrence with a designated workspace preparation step.
/// Store the prompt as private input and place any gate before that step.
pub struct Once<'a> {
    pub due_ms: u64,
    /// Exact name of a `Kind::Code` step that can safely repeat a fetch.
    pub prepare: &'a str,
    pub backoff: Backoff,
}

impl Once<'_> {
    /// Admit one delivery. Reopening preserves the actual start time,
    /// frozen definition, outputs and any outstanding claim.
    ///
    /// # Errors
    /// Refuses early delivery, invalid policies, mismatched inputs or
    /// step names, and the same failures as [`Store::start_or_resume`].
    pub fn start(
        &self,
        store: &Store,
        definition: Definition,
        schedule: &str,
        input: Value,
        now_ms: u64,
    ) -> Result<Run> {
        if !valid(schedule) {
            return Err(conflict());
        }
        let key = format!(
            "timer-{}",
            identity(schedule, &format!("once-{}", self.due_ms))
        );
        let plan = Preparation {
            step: self.prepare.to_owned(),
            backoff: self.backoff,
            started_ms: now_ms,
            last_ms: now_ms,
            delay_ms: self.backoff.initial_ms,
            retry_at_ms: None,
        };
        store
            .begin(
                definition,
                &key,
                Trigger::Scheduled {
                    due_ms: self.due_ms,
                },
                input,
                now_ms,
                Start::Prepare(plan),
            )
            .map(|admission| admission.run)
    }
}

/// The host has positively identified a failed remote fetch. A lost
/// completion or a timeout of the whole step requires reconciliation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FetchFailure {
    Network,
    Other,
}

impl FetchFailure {
    /// Classify English Git diagnostics for a failed remote fetch.
    /// Prefer a typed transport result when available. Ignore remote
    /// progress, private URLs and unrecognized or ambiguous failures.
    #[must_use]
    pub fn git(stderr: &str) -> Self {
        use crate::worktree::fetch::Failure;
        match Failure::git(stderr) {
            Failure::Interrupted | Failure::Unavailable => Self::Network,
            Failure::RefChanged | Failure::Other => Self::Other,
        }
    }
}

#[derive(Serialize, Deserialize, Clone, PartialEq)]
#[serde(deny_unknown_fields)]
pub(in crate::dispatch::workflow) struct Preparation {
    step: String,
    backoff: Backoff,
    started_ms: u64,
    last_ms: u64,
    delay_ms: u64,
    retry_at_ms: Option<u64>,
}

impl Preparation {
    pub(in crate::dispatch::workflow) fn valid(&self, run: &Run) -> bool {
        matches!(run.trigger,Trigger::Scheduled{due_ms} if due_ms<=self.started_ms)
            && self.last_ms >= self.started_ms
            && self.backoff.initial_ms > 0
            && self.backoff.window_ms > 0
            && (self.backoff.initial_ms..=self.backoff.maximum_ms).contains(&self.delay_ms)
            && run
                .definition
                .steps
                .iter()
                .any(|s| s.name == self.step && s.kind == Kind::Code)
            && self.retry_at_ms.is_none_or(|at| {
                run.status == Status::Failed
                    && self.current(run)
                    && self.last_ms - self.started_ms < self.backoff.window_ms
                    && self.last_ms.checked_add(self.delay_ms) == Some(at)
            })
    }

    pub(in crate::dispatch::workflow) fn matches(&self, prior: &Run) -> bool {
        prior
            .preparation
            .as_ref()
            .is_some_and(|p| p.step == self.step && p.backoff == self.backoff)
    }

    fn current(&self, run: &Run) -> bool {
        run.current().is_some_and(|s| s.name == self.step)
    }

    pub(in crate::dispatch::workflow) fn clear_slot(&mut self) {
        self.retry_at_ms = None;
    }
}

impl Run {
    /// Only a known, transient preparation failure has a due retry.
    #[must_use]
    pub fn preparation_retry_ms(&self) -> Option<u64> {
        self.preparation.as_ref()?.retry_at_ms
    }
}

impl Store {
    /// Record a confirmed failure of the claimed preparation step.
    /// The delay is measured from this failure. A final slot can fall
    /// after the retry window. Overflow leaves only manual recovery.
    ///
    /// # Errors
    /// Rejects stale or unrelated claims, clock regression and I/O errors.
    pub fn fail_fetch(&self, claim: &Run, failure: FetchFailure, now_ms: u64) -> Result<Run> {
        self.update(claim, |r| {
            if r.status != Status::Running || !r.preparation.as_ref().is_some_and(|p| p.current(r))
            {
                return Err(conflict());
            }
            let p = r.preparation.as_mut().ok_or_else(conflict)?;
            if now_ms < p.last_ms {
                return Err(conflict());
            }
            p.last_ms = now_ms;
            if failure == FetchFailure::Network && now_ms - p.started_ms < p.backoff.window_ms {
                p.retry_at_ms = now_ms.checked_add(p.delay_ms);
            }
            r.status = Status::Failed;
            Ok(())
        })
    }

    /// Consume one due slot and claim only its original preparation step.
    /// Invoke the fetch after this succeeds. A crash leaves a running claim.
    ///
    /// # Errors
    /// Rejects absent, early, already consumed and superseded slots,
    /// stale receipts and I/O errors. Never start a new run on conflict.
    pub fn claim_preparation_retry(&self, run: &Run, now_ms: u64) -> Result<Run> {
        self.update(run, |r| {
            let p = r.preparation.as_mut().ok_or_else(conflict)?;
            if p.retry_at_ms.is_none_or(|at| at > now_ms) {
                return Err(conflict());
            }
            p.clear_slot();
            p.last_ms = now_ms;
            p.delay_ms = p.delay_ms.saturating_mul(2).min(p.backoff.maximum_ms);
            r.status = Status::Running;
            Ok(())
        })
    }

    /// Drop a slot on edit, pause or supersession. The failed step can
    /// still be retried manually through [`Self::control`].
    ///
    /// # Errors
    /// Rejects absent slots, stale receipts and I/O errors.
    pub fn clear_preparation_retry(&self, run: &Run) -> Result<Run> {
        self.update(run, |r| {
            let p = r.preparation.as_mut().ok_or_else(conflict)?;
            p.retry_at_ms.take().ok_or_else(conflict)?;
            Ok(())
        })
    }
}
