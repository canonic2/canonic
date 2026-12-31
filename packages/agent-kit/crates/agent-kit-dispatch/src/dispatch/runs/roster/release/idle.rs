//! Optional idle retention for providers that wake a parent process.
use super::{Delivery, Loaded, Phase, Run, Tasks, Use, stale};
use crate::{dispatch::runs::origins, relay::Result};
use std::time::Duration;

/// An app-owned child on a run still accepting delegated completions.
/// Supply only open dispositions from the host's current journal.
#[derive(Clone, Copy)]
pub struct Delegation {
    pub child: u64,
    pub origin: u64,
    pub delivery: Delivery,
}

/// Supply this view for an unarchived, undeleted parent. Omit it when
/// the provider does not support a wake after the originating turn.
#[derive(Clone, Copy)]
pub struct Parent<'a> {
    pub task: u64,
    pub tasks: &'a Tasks,
    pub open: &'a [Delegation],
}

/// Host-selected idle timeout and maximum age of an idle session held
/// for delegation. Measure both from the last actual activity. Polls
/// and changes of the child being waited on never restart the clock.
#[derive(Clone, Copy)]
pub struct Idle {
    pub timeout: Duration,
    pub max_age: Duration,
}

impl Idle {
    pub const ANTIGRAVITY: Self = Self {
        timeout: Duration::from_mins(30),
        max_age: Duration::from_hours(4),
    };

    /// Compute external use for [`super::Roster::release`] in idle mode.
    /// Read tasks, open completions, binding and runs under the same
    /// session lock. A timeout never overrides actual use or active work.
    ///
    /// # Errors
    /// Rejects a missing or foreign parent and inconsistent run identities.
    pub fn usage(
        self,
        live: Loaded<'_>,
        elapsed: Duration,
        external: Use,
        parent: Option<Parent<'_>>,
        runs: &[Run],
    ) -> Result<Use> {
        if external != Use::Idle {
            return Ok(external);
        }
        if elapsed < self.timeout {
            return Ok(Use::Pending);
        }
        if elapsed < self.max_age
            && let Some(parent) = parent
            && parent.will_wake(live, runs)?
        {
            return Ok(Use::Pending);
        }
        Ok(Use::Idle)
    }
}

impl Parent<'_> {
    /// Re-evaluate notification eligibility on each idle check. Active
    /// native jobs and queued results have separate retention rules.
    ///
    /// # Errors
    /// Rejects a missing or foreign parent and inconsistent run identities.
    pub fn will_wake(&self, live: Loaded<'_>, runs: &[Run]) -> Result<bool> {
        let task = self.tasks.get(self.task).ok_or_else(stale)?;
        if &task.binding != live.binding {
            return Err(stale());
        }
        if task.stopping() || self.open.is_empty() {
            return Ok(false);
        }
        let owners = origins(runs)?;
        Ok(self.open.iter().any(|entry| {
            matches!(entry.delivery, Delivery::Pending | Delivery::Claimed)
                && owners.get(&entry.origin).is_some_and(|(run, owner)| {
                    *owner == self.task
                        && run.session == live.session
                        && matches!(
                            run.phase,
                            Phase::Terminal | Phase::Active | Phase::Waiting | Phase::Interrupted
                        )
                })
                && self
                    .tasks
                    .get(entry.child)
                    .and_then(crate::dispatch::Task::recipient)
                    == Some(self.task)
        }))
    }
}
