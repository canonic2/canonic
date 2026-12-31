//! Private background work for one host binding and one provider thread.
//! The host observes liveness and controls persistence, labels and prompts.
use super::{Phase, Run, Work, busy, stale};
use crate::{
    dispatch::Binding,
    relay::{Result, error},
};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

pub mod antigravity;
#[cfg(feature = "workflow-sqlite")]
pub mod directory;
mod notices;
mod reconcile;
pub mod release;
pub use notices::{Event, Prompt};
pub use reconcile::TurnItem;

const MAX_JOBS: usize = 4096;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Command,
    Monitor,
    Task,
    Agent,
}

/// The host supplies a stable, opaque identity, including an environment
/// when needed. Use the resumable child ID across replacement turn items.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Item {
    pub id: String,
    pub kind: Kind,
    pub label: String,
    pub awaited: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Cause {
    Restart,
    ProviderExit,
}

/// A host observation for one live job after its provider closed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OnClose {
    /// The job survived, or its status is uncertain.
    Retain,
    /// The host confirmed completion and retained any necessary result.
    Finished,
    /// The job was lost. Keep the run that recorded that loss.
    Lost(Run),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Loss {
    /// The run on which the loss was recorded. May differ from its owner.
    pub recorded_on: u64,
    pub cause: Cause,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Job {
    pub owner: u64,
    pub item: Item,
    pub loss: Option<Loss>,
}

impl Item {
    fn valid(&self) -> bool {
        valid_id(&self.id) && self.label.len() <= 2048 && !self.label.contains(char::is_control)
    }
}

fn valid_id(id: &str) -> bool {
    id.len() <= 512 && !id.trim().is_empty() && !id.contains(char::is_control)
}

/// Serialize this alongside the host's run and delivery history in one
/// private transaction. Never include credentials or unreviewed command text.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Snapshot {
    version: u8,
    binding: Binding,
    session: u64,
    jobs: Vec<Job>,
}

#[derive(Clone, PartialEq, Eq)]
pub struct Roster {
    binding: Binding,
    session: u64,
    jobs: BTreeMap<String, Job>,
}

impl Roster {
    /// # Errors
    /// Refuses incomplete identities.
    pub fn new(binding: Binding, session: u64) -> Result<Self> {
        if !binding.complete() {
            return Err(stale());
        }
        Ok(Self {
            binding,
            session,
            jobs: BTreeMap::new(),
        })
    }

    /// Register observed work once. Repeat observations are idempotent until
    /// a loss is recorded. A repeated start can never revive a lost job.
    ///
    /// # Errors
    /// Rejects unstarted or foreign work, collisions and invalid or excessive entries.
    pub fn track(&mut self, run: Run, item: Item) -> Result<bool> {
        if run.session != self.session
            || !matches!(run.phase, Phase::Active | Phase::Waiting | Phase::Terminal)
        {
            return Err(stale());
        }
        let job = Job {
            owner: run.ordinal,
            item,
            loss: None,
        };
        if let Some(previous) = self.jobs.get(&job.item.id) {
            return if previous == &job {
                Ok(false)
            } else {
                Err(stale())
            };
        }
        if !job.item.valid() || self.jobs.len() >= MAX_JOBS {
            return Err(stale());
        }
        self.jobs.insert(job.item.id.clone(), job);
        Ok(true)
    }

    /// Record a confirmed loss. The provider's exit alone need not mean all
    /// commands stopped. Reconcile each identity before calling.
    ///
    /// # Errors
    /// Rejects another thread, missing records and conflicting reports.
    pub fn lost(&mut self, id: &str, recorded_on: Run, cause: Cause) -> Result<()> {
        if recorded_on.session != self.session
            || matches!(
                recorded_on.phase,
                Phase::Queued | Phase::Held | Phase::CancelledBeforeStart | Phase::RolledBack
            )
        {
            return Err(stale());
        }
        let entry = self.jobs.get_mut(id).ok_or_else(stale)?;
        let loss = Loss {
            recorded_on: recorded_on.ordinal,
            cause,
        };
        if entry.loss.is_some_and(|old| old != loss) {
            return Err(stale());
        }
        entry.loss = Some(loss);
        Ok(())
    }

    /// Promote detached work to awaited work without a retire/reinsert
    /// window. Retain the returned observation until delivery is confirmed.
    ///
    /// # Errors
    /// Refuses changed, missing or already lost jobs.
    pub fn await_result(&mut self, observed: &Job) -> Result<Job> {
        let entry = self.jobs.get_mut(&observed.item.id).ok_or_else(stale)?;
        if entry != observed || entry.loss.is_some() {
            return Err(stale());
        }
        entry.item.awaited = true;
        Ok(entry.clone())
    }

    /// Retire a completed job or a loss after reconciliation. Retain losses
    /// as long as rollback could make their notices relevant.
    ///
    /// # Errors
    /// Refuses a stale observation, including a late completion after a loss.
    pub fn retire(&mut self, observed: &Job) -> Result<()> {
        if self.jobs.get(&observed.item.id) != Some(observed) {
            return Err(stale());
        }
        self.jobs.remove(&observed.item.id);
        Ok(())
    }

    pub fn jobs(&self) -> impl Iterator<Item = &Job> {
        self.jobs.values()
    }

    /// Reconcile the entire provider exit using already collected evidence.
    /// The callback should be pure. Existing losses stay available to notices
    /// and rollback. An error leaves the roster unchanged.
    ///
    /// # Errors
    /// Rejects a failed observation or a loss recorded outside this session.
    pub fn provider_closed(&mut self, decide: impl FnMut(&Job) -> Result<OnClose>) -> Result<()> {
        self.reconcile(Cause::ProviderExit, &[], decide)
    }

    /// Translate to the current run view. An awaited loss holds its original
    /// task for reconciliation. A detached loss has a notice only.
    ///
    /// # Errors
    /// Refuses missing, duplicate or foreign run records.
    pub fn work(&self, runs: &[Run]) -> Result<Vec<Work>> {
        let index: BTreeMap<_, _> = runs.iter().map(|r| (r.ordinal, r)).collect();
        if index.len() != runs.len() {
            return Err(stale());
        }
        let mut work = Vec::new();
        for job in self.jobs.values() {
            let owner = index.get(&job.owner).ok_or_else(stale)?;
            if owner.session != self.session {
                return Err(stale());
            }
            if let Some(loss) = job.loss {
                if index
                    .get(&loss.recorded_on)
                    .is_none_or(|r| r.session != self.session)
                {
                    return Err(stale());
                }
                if job.item.awaited && owner.phase != Phase::RolledBack {
                    work.push(Work::Lost(job.owner));
                }
            } else if job.item.awaited {
                work.push(Work::Awaited(job.owner));
            } else {
                work.push(Work::Detached(job.owner));
            }
        }
        Ok(work)
    }

    #[must_use]
    /// A versioned JSON value for host-owned private storage.
    pub fn snapshot(&self) -> serde_json::Value {
        serde_json::json!({"version":1,"binding":self.binding,"session":self.session,
            "jobs":self.jobs.values().collect::<Vec<_>>()})
    }

    /// Restore only within the expected binding and thread. Recheck the
    /// host's authorization for every job before returning a roster.
    ///
    /// # Errors
    /// Refuses unsupported versions, invalid, duplicate and unauthorized jobs.
    pub fn recover(
        record: serde_json::Value,
        binding: &Binding,
        session: u64,
        mut authorize: impl FnMut(&Job) -> bool,
    ) -> Result<Self> {
        let version = record["version"].as_u64().ok_or_else(stale)?;
        if version != 1 {
            return Err(error(
                "agent_roster_version",
                "Unsupported roster version. Open with a compatible Agent Kit release",
            ));
        }
        let snapshot: Snapshot = serde_json::from_value(record).map_err(|_| stale())?;
        if &snapshot.binding != binding
            || snapshot.session != session
            || snapshot.jobs.len() > MAX_JOBS
        {
            return Err(stale());
        }
        let mut restored = Self::new(snapshot.binding, session)?;
        for job in snapshot.jobs {
            if !job.item.valid() || restored.jobs.insert(job.item.id.clone(), job).is_some() {
                return Err(stale());
            }
        }
        if !restored.jobs.values().all(&mut authorize) {
            return Err(error("agent_permission", "Roster authorization denied"));
        }
        Ok(restored)
    }
}
