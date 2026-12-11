//! Automatic reconciliation: an owner settles the work a lost owner left
//! unsettled, and retries blocked cleanup, without a user step.
//!
//! Each pass plans the unsettled records with [`super::recovery::plan`] and
//! runs their ready steps through the same receipt-checked recovery a person
//! could request. Prerequisite generations run before their execution. A
//! signaled process gets further passes while it exits; anything else that
//! stays unchanged is blocked. Every owner start, every mutating command and
//! a drain start a pass; one with nothing unsettled ends after planning.
//! Blocked records are retried on a backing-off timer for as long as the owner
//! lives, so a cleared outside condition settles without a command: a newer
//! Hub build's client cannot send this manager one.

#[cfg(unix)]
use super::engine::{Engine, lock};
#[cfg(unix)]
use super::manager::admission::Pin;
#[cfg(unix)]
use super::model::{Action, Result, RuntimeState, now};
#[cfg(unix)]
use serde_json::Value;
#[cfg(unix)]
use std::{
    sync::{Arc, Weak, atomic::Ordering},
    time::{Duration, Instant},
};

/// Passes before unchanged records count as blocked. With the doubling
/// delay this spans about half a minute, past the guard's TERM-then-KILL window.
#[cfg(unix)]
const PASSES: u32 = 10;
#[cfg(unix)]
const FIRST_DELAY: Duration = Duration::from_millis(50);
#[cfg(unix)]
const LAST_DELAY: Duration = Duration::from_secs(4);
/// How long one pass waits for the runtime recovery workers it started.
#[cfg(unix)]
const WORKER_WAIT: Duration = Duration::from_secs(30);
/// Delay before the first timed retry of blocked records; it doubles up to
/// [`BLOCKED_LAST`] while they stay blocked.
#[cfg(unix)]
const BLOCKED_FIRST: Duration = Duration::from_secs(15);
#[cfg(unix)]
const BLOCKED_LAST: Duration = Duration::from_mins(5);

/// The owner's timed retry of blocked records.
#[derive(Debug, Default)]
pub(crate) struct Retry {
    pub(crate) scheduled_at: Option<u64>,
    /// The last scheduled delay; cleared once nothing is blocked.
    #[cfg(unix)]
    delay: Option<Duration>,
}

#[cfg(unix)]
impl Retry {
    /// The next delay, or `None` when a retry is already scheduled.
    fn schedule(&mut self) -> Option<Duration> {
        if self.scheduled_at.is_some() {
            return None;
        }
        let delay = self
            .delay
            .map_or(BLOCKED_FIRST, |last| (last * 2).min(BLOCKED_LAST));
        self.scheduled_at = Some(now().saturating_add(delay.as_secs()));
        self.delay = Some(delay);
        Some(delay)
    }
}

/// How a run of passes ended.
#[cfg(unix)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Outcome {
    Settled,
    Blocked,
}

/// One planned recovery: the operation, its generation and the generations it waits for.
#[cfg(unix)]
#[derive(Clone, Debug, PartialEq, Eq)]
struct Step {
    operation: String,
    generation: String,
    depends_on: Vec<String>,
}

#[cfg(unix)]
impl Engine {
    /// Starts settling unsettled records in the background unless a pass is
    /// already running; the owner stays pinned until it ends.
    pub(crate) fn settle_interrupted(self: &Arc<Self>) {
        self.start_reconciliation(false);
    }

    #[cfg(unix)]
    pub(crate) fn reconcile_blocked_runtime(self: &Arc<Self>) {
        self.start_reconciliation(true);
    }

    fn start_reconciliation(self: &Arc<Self>, retry_if_busy: bool) {
        if !self.reconciles.load(Ordering::SeqCst) {
            return;
        }
        // An active pass may already have read its final inventory, such as an
        // escaped process that has exited since. It plans again before it ends
        // instead of reporting the records blocked. Ask before checking for a
        // pass: a pass that ends between the check and the request would
        // otherwise miss it, leaving the records to the blocked-retry timer.
        // A pass this call starts clears the request itself.
        self.reconcile_again.store(true, Ordering::SeqCst);
        if self.reconciling.swap(true, Ordering::SeqCst) {
            if retry_if_busy {
                self.after_passes(Outcome::Blocked);
            }
            return;
        }
        if self.pins.pin(Pin::Reconcile).is_err() {
            self.reconciling.store(false, Ordering::SeqCst);
            return;
        }
        let engine = Arc::clone(self);
        std::thread::spawn(move || {
            let outcome = loop {
                engine.reconcile_again.store(false, Ordering::SeqCst);
                let outcome = engine.settle_unsettled();
                if !engine.reconcile_again.load(Ordering::SeqCst) {
                    break outcome;
                }
            };
            engine.after_passes(outcome);
            engine.pins.unpin(&Pin::Reconcile);
            engine.reconciling.store(false, Ordering::SeqCst);
            // A request between the last check and the release above found
            // this pass still running; start the pass it asked for.
            if engine.reconcile_again.swap(false, Ordering::SeqCst) {
                engine.settle_interrupted();
            }
        });
    }

    /// Schedules a timed retry while records stay blocked. The timer holds
    /// the owner weakly: it neither keeps an in-process owner open nor pins
    /// a manager, which blocked runtime records already hold.
    fn after_passes(self: &Arc<Self>, outcome: Outcome) {
        let delay = {
            let Ok(mut retry) = lock(&self.blocked_retry) else {
                return;
            };
            if outcome == Outcome::Settled {
                retry.delay = None;
                return;
            }
            match retry.schedule() {
                Some(delay) => delay,
                None => return,
            }
        };
        let engine = Arc::downgrade(self);
        std::thread::spawn(move || Self::retry_after(&engine, delay));
    }

    fn retry_after(engine: &Weak<Self>, delay: Duration) {
        let deadline = Instant::now() + delay;
        while Instant::now() < deadline {
            if engine.strong_count() == 0 {
                return;
            }
            std::thread::sleep(
                Duration::from_millis(250).min(deadline.saturating_duration_since(Instant::now())),
            );
        }
        let Some(engine) = engine.upgrade() else {
            return;
        };
        if let Ok(mut retry) = lock(&engine.blocked_retry) {
            retry.scheduled_at = None;
        }
        engine.settle_interrupted();
    }

    /// Starts reconciliation and waits up to `limit` for it, so the request
    /// that opened this owner sees settled records; slower passes continue
    /// in the background.
    /// Serving owners call this once when they open; it also enables the
    /// passes later mutating requests start.
    pub(crate) fn settle_interrupted_within(self: &Arc<Self>, limit: Duration) {
        self.reconciles.store(true, Ordering::SeqCst);
        self.settle_interrupted();
        let deadline = Instant::now() + limit;
        while self.reconciling.load(Ordering::SeqCst) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// Runs passes until nothing is unsettled or the remaining records stop changing.
    fn settle_unsettled(self: &Arc<Self>) -> Outcome {
        let mut previous: Option<Vec<Step>> = None;
        let mut delay = FIRST_DELAY;
        for _ in 0..PASSES {
            let Ok(mut steps) = self.reconciliation_steps() else {
                return Outcome::Blocked;
            };
            if self.stopping.load(Ordering::SeqCst) {
                // A draining owner finishes cleanup of its own runtime
                // records, which hold it open, but starts no other effects.
                self.retain_runtime_steps(&mut steps);
            }
            if steps.is_empty() {
                return Outcome::Settled;
            }
            if previous.as_ref() == Some(&steps) && !self.termination_pending(&steps) {
                return Outcome::Blocked;
            }
            let planned: Vec<&str> = steps.iter().map(|step| step.generation.as_str()).collect();
            for step in steps.iter().filter(|step| {
                step.depends_on
                    .iter()
                    .all(|id| !planned.contains(&id.as_str()))
            }) {
                // Each recovery records its own outcome; a refusal leaves the
                // record for a later pass or the next command.
                let _ = self.dispatch(Action::Recover {
                    operation: step.operation.clone(),
                    generation: step.generation.clone(),
                    settle_compose_creation: true,
                });
            }
            self.await_runtime_recoveries();
            previous = Some(steps);
            std::thread::sleep(delay);
            delay = (delay * 2).min(LAST_DELAY);
        }
        Outcome::Blocked
    }

    /// Keeps the steps that settle runtime generations and executions.
    fn retain_runtime_steps(&self, steps: &mut Vec<Step>) {
        let Ok(store) = lock(&self.store) else {
            steps.clear();
            return;
        };
        let state = &store.state;
        steps.retain(|step| {
            state.runs.contains_key(&step.generation)
                || state.executions.executions.contains_key(&step.generation)
        });
    }

    fn reconciliation_steps(&self) -> Result<Vec<Step>> {
        let store = lock(&self.store)?;
        // The untruncated steps: a pass that took only the diagnostic plan's
        // first 64 would retry the same blocked records forever.
        let steps = super::recovery::steps(&self.unsettled_records(&store), None);
        let text = |value: &Value| value.as_str().map(str::to_owned);
        Ok(steps
            .iter()
            .filter_map(|step| {
                Some(Step {
                    operation: text(&step["operation"])?,
                    generation: text(&step["generation"])?,
                    depends_on: step["depends_on"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(text)
                        .collect(),
                })
            })
            .collect())
    }

    /// Whether a planned generation is only waiting for signaled processes to exit.
    fn termination_pending(&self, steps: &[Step]) -> bool {
        let Ok(store) = lock(&self.store) else {
            return false;
        };
        steps.iter().any(|step| {
            store.state.runs.get(&step.generation).is_some_and(|run| {
                run.state != RuntimeState::Stopped
                    && !run.cleanup_errors.is_empty()
                    && !run.has_cleanup_blocker()
            })
        })
    }

    fn await_runtime_recoveries(&self) {
        let deadline = Instant::now() + WORKER_WAIT;
        while Instant::now() < deadline
            && lock(&self.runtime_recoveries).is_ok_and(|pending| !pending.is_empty())
        {
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

#[cfg(test)]
#[cfg(unix)]
mod tests {
    use super::{BLOCKED_FIRST, BLOCKED_LAST, Retry};

    #[test]
    fn blocked_retries_back_off_one_at_a_time_and_restart_after_settling() {
        let mut retry = Retry::default();
        assert_eq!(retry.schedule(), Some(BLOCKED_FIRST));
        // A pass ending while a retry is pending schedules no second timer.
        assert_eq!(retry.schedule(), None);
        let mut delays = Vec::new();
        for _ in 0..8 {
            retry.scheduled_at = None;
            delays.push(retry.schedule().unwrap());
        }
        assert_eq!(delays[0], BLOCKED_FIRST * 2);
        assert!(delays.windows(2).all(|pair| pair[0] <= pair[1]));
        assert_eq!(*delays.last().unwrap(), BLOCKED_LAST);
        retry.scheduled_at = None;
        retry.delay = None;
        assert_eq!(retry.schedule(), Some(BLOCKED_FIRST));
    }
}
