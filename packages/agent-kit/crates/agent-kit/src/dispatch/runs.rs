//! Project host-observed runs and background work onto delegated tasks.
//! Each follow-up can own a different task even on the same native session.
//! Rebuild from a consistent, authorized view before settling or releasing.
use super::{Tasks, busy, stale};
use crate::relay::Result;
use std::collections::{BTreeMap, BTreeSet};

pub mod context;
#[cfg(feature = "workflow-sqlite")]
pub mod output;
pub mod reads;
pub mod restart;
pub mod roster;

/// Run ordinals increase within one supervised group. Both kinds of
/// successor inherit the originating task. Only a continuation replaces
/// interrupted work. A wake triggered by a nested child does not.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    Task(u64),
    Wake(u64),
    Continuation(u64),
}

/// Observed lifecycle. Use `Interrupted` only for work awaiting
/// reconciliation. A confirmed cancellation can have a terminal result.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    Queued,
    Held,
    Active,
    Waiting,
    Interrupted,
    Terminal,
    CancelledBeforeStart,
    RolledBack,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Run {
    pub ordinal: u64,
    pub session: u64,
    pub source: Source,
    pub phase: Phase,
}

/// One current background observation for the run that started it.
/// The host classifies commands, watches and nested work.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Work {
    /// Blocks both the owning task and session release.
    Awaited(u64),
    /// Keeps the session in use even after the task has reported.
    Detached(u64),
    /// An awaited operation was lost. Reconcile its original run.
    Lost(u64),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Decision {
    /// Active, waiting, queued or still awaiting background work.
    Wait(u64),
    /// The indicated interruption has no replacement yet.
    Reconcile(u64),
    /// Only this terminal run may provide the task result.
    Report(u64),
}

/// Completion evidence for the host's task history, without child output.
/// The parent owns this task even when no message was queued for it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Settlement {
    pub task: u64,
    pub run: u64,
    pub parent: u64,
    pub queued: bool,
}

#[derive(Default)]
struct Progress {
    cancellable: Vec<Run>,
    executing: Option<u64>,
    queued: Option<u64>,
    awaited: Option<u64>,
    interrupted: Option<Run>,
    terminal: Option<u64>,
}

impl Progress {
    fn decision(&self) -> Option<Decision> {
        self.executing
            .or(self.queued)
            .or(self.awaited)
            .map(Decision::Wait)
            .or_else(|| self.interrupted.map(|run| Decision::Reconcile(run.ordinal)))
            .or_else(|| self.terminal.map(Decision::Report))
    }
}

/// A group-scoped view. Native session IDs and task IDs belong to the host.
/// Reported tasks can still have running detached commands in this view.
pub struct Runs {
    tasks: BTreeMap<u64, Progress>,
    sessions: BTreeSet<u64>,
    interrupted_sessions: BTreeSet<u64>,
}

/// Resolve each run once in ordinal order. A wake or continuation can
/// reference only an earlier run in this group.
fn origins(runs: &[Run]) -> Result<BTreeMap<u64, (&Run, u64)>> {
    let mut ordered: Vec<_> = runs.iter().collect();
    ordered.sort_unstable_by_key(|run| run.ordinal);
    let mut index: BTreeMap<u64, (&Run, u64)> = BTreeMap::new();
    for run in ordered {
        let owner = match run.source {
            Source::Task(task) => task,
            Source::Wake(parent) | Source::Continuation(parent) => {
                index.get(&parent).ok_or_else(stale)?.1
            }
        };
        if index.insert(run.ordinal, (run, owner)).is_some() {
            return Err(stale());
        }
    }
    Ok(index)
}

impl Runs {
    /// Index a host snapshot, including any prior runs referenced by wakes,
    /// continuations and current work. Input order is immaterial.
    ///
    /// # Errors
    /// Rejects duplicate ordinals, dangling or cyclic references and
    /// contradictory work attributed to an unstarted or rolled-back run.
    pub fn observe(runs: &[Run], work: &[Work]) -> Result<Self> {
        let ordered = origins(runs)?;
        let mut replaced = BTreeSet::new();
        let mut lost = BTreeSet::new();
        let mut view = Self {
            tasks: BTreeMap::new(),
            sessions: BTreeSet::new(),
            interrupted_sessions: BTreeSet::new(),
        };
        for (&id, &(run, owner)) in &ordered {
            let progress = view.tasks.entry(owner).or_default();
            if matches!(
                run.phase,
                Phase::Active | Phase::Waiting | Phase::Queued | Phase::Held
            ) {
                progress.cancellable.push(*run);
            }
            match run.phase {
                Phase::Active | Phase::Waiting => {
                    view.sessions.insert(run.session);
                    progress.executing = Some(id);
                }
                Phase::Queued => progress.queued = Some(id),
                Phase::Terminal => progress.terminal = Some(id),
                Phase::Interrupted => {
                    lost.insert(id);
                }
                Phase::Held | Phase::CancelledBeforeStart | Phase::RolledBack => continue,
            }
            if let Source::Continuation(original) = run.source {
                replaced.insert(original);
            }
        }
        for &item in work {
            let id = match item {
                Work::Awaited(id) | Work::Detached(id) | Work::Lost(id) => id,
            };
            let (run, owner) = ordered.get(&id).ok_or_else(stale)?;
            if matches!(
                run.phase,
                Phase::Held | Phase::Queued | Phase::CancelledBeforeStart | Phase::RolledBack
            ) {
                return Err(stale());
            }
            if matches!(item, Work::Lost(_)) {
                lost.insert(id);
                continue;
            }
            view.sessions.insert(run.session);
            if matches!(item, Work::Awaited(_)) {
                let progress = view.tasks.get_mut(owner).ok_or_else(stale)?;
                progress.awaited = progress.awaited.max(Some(id));
            }
        }
        for &id in lost.difference(&replaced) {
            let (run, owner) = ordered.get(&id).ok_or_else(stale)?;
            view.interrupted_sessions.insert(run.session);
            view.tasks.get_mut(owner).ok_or_else(stale)?.interrupted = Some(**run);
        }
        Ok(view)
    }

    /// Returns none when no reportable or pending run exists for this task.
    #[must_use]
    pub fn decision(&self, task: u64) -> Option<Decision> {
        self.tasks.get(&task)?.decision()
    }

    /// Active, waiting, queued and held runs of this task in ordinal order.
    /// Follow-ups and wakes retain the originating task, even when another
    /// task shares its session. Map ordinals to drafts under the same lock
    /// as the queue change. Check background jobs separately with the roster.
    #[must_use]
    pub fn cancellable(&self, task: u64) -> &[Run] {
        self.tasks.get(&task).map_or(&[], |p| &p.cancellable)
    }

    /// An executing run or live command still needs this session. Check
    /// other users of the native session independently before releasing.
    #[must_use]
    pub fn in_use(&self, session: u64) -> bool {
        self.sessions.contains(&session)
    }

    /// Enqueue reviewed output only for the run that owes the result.
    /// Use a fresh snapshot within the host's settlement transaction.
    ///
    /// # Errors
    /// Rejects a pending task, mismatched run, or failed tree settlement.
    pub fn report(&self, tasks: &mut Tasks, task: u64, run: u64, text: String) -> Result<u64> {
        self.require_terminal(task, run)?;
        tasks.finish_with_result(task, text)
    }

    /// Complete the owning run according to its parent notification policy.
    /// Observe-only children settle without reading or storing a result.
    /// Use a pure callback within the host's settlement transaction.
    ///
    /// # Errors
    /// Refuses stale or pending runs, roots, stopped children and failed
    /// preparation or delivery. A refusal keeps the child attached.
    pub fn settle(
        &self,
        tasks: &mut Tasks,
        task: u64,
        run: u64,
        reviewed: impl FnOnce() -> Result<String>,
    ) -> Result<Settlement> {
        self.require_terminal(task, run)?;
        let child = tasks.settled(task)?;
        let parent = child.parent().ok_or_else(stale)?;
        if child.stopping() {
            return Err(stale());
        }
        let queued = child.recipient().is_some();
        if queued {
            tasks.finish_with_result(task, reviewed()?)?;
        } else {
            tasks.finish(task)?;
        }
        Ok(Settlement {
            task,
            run,
            parent,
            queued,
        })
    }

    fn require_terminal(&self, task: u64, run: u64) -> Result<()> {
        match self.decision(task) {
            Some(Decision::Report(id)) if id == run => Ok(()),
            Some(Decision::Wait(_) | Decision::Reconcile(_)) => Err(busy()),
            Some(Decision::Report(_)) | None => Err(stale()),
        }
    }
}
