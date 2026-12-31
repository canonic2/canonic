//! Opt-in admission for an interrupted task or lost awaited work.
//! The supervisor owns authorization, liveness checks and the thread log.
//! Supply observations for one provider thread in the same transaction.
use super::{Decision, Phase, Run, Runs, Tasks, stale};
use crate::{
    dispatch::{Binding, Recovery, TaskTurn},
    relay::Result,
};

mod turns;
pub use turns::Turns;

/// Explicit host state. A completed run with lost work can still be open.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Thread {
    Open,
    Archived,
    Deleted,
    Settled,
    SnoozedUntil(u64),
}

/// Classify the provider's receipt separately from the supervisor's exit.
/// Only use a terminal outcome when the provider accepted the prompt.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    Running,
    Completed,
    Failed,
    Interrupted,
    Cancelled,
    /// The provider confirmed it discarded the prompt before delivery.
    Dropped,
    /// A missing reply or unreconciled delivery.
    Uncertain,
}

/// A goal can span multiple native turns on the same task attempt.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Turn {
    pub attempt: [u8; 16],
    pub id: u64,
    pub ordinal: u64,
    pub status: Status,
}

/// Outstanding requests in the thread and closed requests needing review.
/// Exclude answered requests and closed requests that can be resumed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Request {
    /// Pending approval, question or other human decision.
    Pending,
    /// A cancelled or expired request that could only be answered in place.
    Lost {
        turn: u64,
    },
    /// A follow-up delivered through ordinary messages.
    Message,
    DynamicTool,
    AuthRefresh,
}

/// A secret prompt carries only its owning run and cancellation time.
/// Exclude fulfilled prompts. Never supply the requested secret.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Secret {
    Pending { run: u64 },
    Cancelled { run: u64, at: u64 },
}

/// Recheck the hold against fresh evidence before continuing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Hold {
    Archived,
    Deleted,
    Settled,
    SnoozedUntil(u64),
    Running,
    Uncertain,
    ProviderEnded,
    Request,
    Secret,
    WaitingForInput,
}

/// A hold does not authorize a retry. A fresh attempt must be persisted
/// before starting a worker.
pub enum Admission {
    Held(Hold),
    Claimed(TaskTurn),
}

pub struct Review<'a> {
    /// The interrupted run or the completed owner of awaited lost work.
    pub source: Run,
    /// Supervisor key recorded with the source's active provider attempt.
    pub attempt: [u8; 16],
    pub completed_at: Option<u64>,
    pub thread: Thread,
    pub turns: &'a Turns,
    pub requests: &'a [Request],
    pub secrets: &'a [Secret],
}

impl Review<'_> {
    /// Inspect without mutating task state. Use one clock for all times.
    /// A clear review is only one prerequisite for a restart. The host
    /// must confirm that the old worker has stopped and the log is complete.
    ///
    /// # Errors
    /// Refuses invalid source phases and foreign native turn evidence.
    pub fn hold(&self, now: u64) -> Result<Option<Hold>> {
        if !matches!(self.source.phase, Phase::Interrupted | Phase::Terminal)
            || self.turns.session != self.source.session
        {
            return Err(stale());
        }
        match self.thread {
            Thread::Archived => return Ok(Some(Hold::Archived)),
            Thread::Deleted => return Ok(Some(Hold::Deleted)),
            Thread::Settled => return Ok(Some(Hold::Settled)),
            Thread::SnoozedUntil(end) if end > now => return Ok(Some(Hold::SnoozedUntil(end))),
            Thread::Open | Thread::SnoozedUntil(_) => {}
        }
        let latest = self.turns.latest(self.attempt);
        if let Some(turn) = latest {
            match turn.status {
                Status::Running => return Ok(Some(Hold::Running)),
                Status::Uncertain => return Ok(Some(Hold::Uncertain)),
                Status::Completed | Status::Failed | Status::Interrupted
                    if self.source.phase == Phase::Interrupted =>
                {
                    return Ok(Some(Hold::ProviderEnded));
                }
                _ => {}
            }
        }
        if self.requests.iter().any(|request| match request {
            Request::Pending => true,
            Request::Lost { turn } => latest.is_some_and(|t| t.id == *turn),
            Request::Message | Request::DynamicTool | Request::AuthRefresh => false,
        }) {
            return Ok(Some(Hold::Request));
        }
        if self.secrets.iter().any(|request| match *request {
            Secret::Pending { run } => run == self.source.ordinal,
            Secret::Cancelled { run, at } => {
                run == self.source.ordinal && Some(at) == self.completed_at
            }
        }) {
            return Ok(Some(Hold::Secret));
        }
        Ok(None)
    }

    /// Claim a continuation only for the exact task and source selected
    /// by `Runs::observe`. A review hold preserves the old claim. Reaching
    /// the retry limit commits a durable wait for explicit input instead.
    ///
    /// # Errors
    /// Refuses mismatched bindings, attempts or runs, stopped tasks,
    /// invalid evidence and failures to issue a new claim.
    pub fn resume(
        &self,
        runs: &Runs,
        tasks: &mut Tasks,
        task: u64,
        now: u64,
        limit: u32,
    ) -> Result<Admission> {
        let owner = tasks.get(task).ok_or_else(stale)?;
        let prior = owner.turn().ok_or_else(stale)?;
        let progress = runs.tasks.get(&task).ok_or_else(stale)?;
        if owner.stopping()
            || owner.binding != self.turns.binding
            || prior.key() != self.attempt
            || progress.interrupted != Some(self.source)
            || progress.decision() != Some(Decision::Reconcile(self.source.ordinal))
        {
            return Err(stale());
        }
        if prior.waiting() {
            return Ok(Admission::Held(Hold::WaitingForInput));
        }
        if let Some(reason) = self.hold(now)? {
            return Ok(Admission::Held(reason));
        }
        let next = tasks.recover_turn(task, prior, Recovery::Continue { limit })?;
        Ok(if next.waiting() {
            Admission::Held(Hold::WaitingForInput)
        } else {
            Admission::Claimed(next)
        })
    }
}
