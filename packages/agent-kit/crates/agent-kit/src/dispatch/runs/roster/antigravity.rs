//! Antigravity command waits across ACP turns. Keep this index private
//! to one live provider connection. Only a hold is stored in the roster.
//! Releasing a hold never interrupts the process.
use super::{Item, Job, Kind, MAX_JOBS, Roster, Run, release::Loaded, stale};
use crate::{
    acp::{Update, UpdateKind},
    relay::Result,
};
use std::{collections::BTreeMap, time::Duration};

pub const T3_SILENCE: Duration = Duration::from_mins(30);

struct Entry {
    origin: Run,
    job: Job,
    last: Duration,
    ended: bool,
}

impl Entry {
    fn check(&self, roster: &Roster, now: Duration) -> Result<()> {
        let live = roster.jobs.get(&self.job.item.id);
        if self.ended || now < self.last || live != self.job.item.awaited.then_some(&self.job) {
            return Err(stale());
        }
        Ok(())
    }

    fn set(&mut self, roster: &mut Roster, waiting: bool, now: Duration) -> Result<()> {
        if waiting != self.job.item.awaited {
            if waiting {
                roster.track(
                    self.origin,
                    Item {
                        awaited: true,
                        ..self.job.item.clone()
                    },
                )?;
            } else {
                roster.retire(&self.job)?;
            }
            self.job.item.awaited = waiting;
        }
        self.last = now;
        Ok(())
    }
}

/// Retain step identities until the session ends, including finished
/// commands. A delayed task ID must never bind to a replacement.
pub struct Commands<'a> {
    owner: Loaded<'a>,
    silence: Duration,
    steps: BTreeMap<u64, Entry>,
    calls: BTreeMap<String, u64>,
}

impl<'a> Commands<'a> {
    /// # Errors
    /// Refuses an ambiguous conversation ID or an empty hold interval.
    pub fn new(owner: Loaded<'a>, silence: Duration) -> Result<Self> {
        let name = owner.native;
        if name.trim().is_empty()
            || name.contains('/')
            || name.chars().any(char::is_control)
            || silence.is_zero()
        {
            return Err(stale());
        }
        Ok(Self {
            owner,
            silence,
            steps: BTreeMap::new(),
            calls: BTreeMap::new(),
        })
    }

    /// Recheck the binding and connection on every edit. Only pass
    /// authorized updates and wait requests for this live session.
    ///
    /// # Errors
    /// Rejects a rebind, a foreign roster or a different session.
    pub fn edit<'s>(
        &'s mut self,
        live: Loaded<'_>,
        roster: &'s mut Roster,
    ) -> Result<Edit<'s, 'a>> {
        if self.owner != live || live.session != roster.session || live.binding != &roster.binding {
            return Err(stale());
        }
        Ok(Edit {
            commands: self,
            roster,
        })
    }
}

pub struct Edit<'s, 'a> {
    commands: &'s mut Commands<'a>,
    roster: &'s mut Roster,
}

impl Edit<'_, '_> {
    /// Bind the task number from the session step that actually launched
    /// the command to its tool call ID. Never infer it from list position.
    /// Use a monotonic time relative to this connection throughout.
    ///
    /// # Errors
    /// Refuses duplicate or excess identities and unstarted or foreign commands.
    pub fn register(&mut self, step: u64, origin: Run, item: Item, now: Duration) -> Result<()> {
        if item.kind != Kind::Command
            || self.commands.calls.contains_key(&item.id)
            || self.commands.steps.contains_key(&step)
            || self.commands.steps.len() >= MAX_JOBS
            || self.roster.jobs.contains_key(&item.id)
        {
            return Err(stale());
        }
        self.roster.track(origin, item.clone())?;
        let job = Job {
            owner: origin.ordinal,
            item,
            loss: None,
        };
        if !job.item.awaited {
            self.roster.retire(&job)?;
        }
        self.commands.calls.insert(job.item.id.clone(), step);
        self.commands.steps.insert(
            step,
            Entry {
                origin,
                job,
                last: now,
                ended: false,
            },
        );
        Ok(())
    }

    /// Change only the named hold, including after a prior release or
    /// silence expiry. Check command liveness and access before changing
    /// it. Repeated requests for an active wait renew the hold.
    ///
    /// # Errors
    /// Refuses foreign, missing, finished, denied and ambiguous commands.
    pub fn wait(
        &mut self,
        name: &str,
        waiting: bool,
        now: Duration,
        running: impl FnOnce(&Job) -> bool,
    ) -> Result<()> {
        let task = match name.split_once('/') {
            Some((owner, id)) if owner == self.commands.owner.native => id,
            Some(_) => return Err(stale()),
            None => name,
        };
        let number = task.strip_prefix("task-").ok_or_else(stale)?;
        if (number.len() > 1 && number.starts_with('0'))
            || !number.bytes().all(|b| b.is_ascii_digit())
        {
            return Err(stale());
        }
        let step = number.parse::<u64>().map_err(|_| stale())?;
        let entry = self.commands.steps.get_mut(&step).ok_or_else(stale)?;
        entry.check(self.roster, now)?;
        if !running(&entry.job) {
            return Err(stale());
        }
        entry.set(self.roster, waiting, now)
    }

    /// Process a native tool update even while another prompt is active.
    /// Returns true when a known live command ends. A replay cannot renew
    /// or retire another command's hold.
    ///
    /// # Errors
    /// Refuses a foreign session, missing tool identity or stale roster.
    pub fn observe(&mut self, update: &Update, now: Duration) -> Result<bool> {
        if update.session != self.commands.owner.native {
            return Err(stale());
        }
        if !matches!(update.kind, UpdateKind::Tool | UpdateKind::ToolChange) {
            return Ok(false);
        }
        let id = update.data["toolCallId"].as_str().ok_or_else(stale)?;
        let ended = matches!(
            update.data["status"].as_str(),
            Some("completed" | "failed" | "cancelled")
        );
        self.record(id, ended, now)
    }

    /// Confirm a terminal status observed independently of ACP. Save the
    /// result before retiring its hold. A repeated exit returns false.
    ///
    /// # Errors
    /// Refuses a time reversal or changed roster.
    pub fn finished(&mut self, id: &str, now: Duration) -> Result<bool> {
        self.record(id, true, now)
    }

    fn record(&mut self, id: &str, ended: bool, now: Duration) -> Result<bool> {
        let Some(step) = self.commands.calls.get(id) else {
            return Ok(false);
        };
        let entry = self.commands.steps.get_mut(step).ok_or_else(stale)?;
        if entry.ended {
            return Ok(false);
        }
        entry.check(self.roster, now)?;
        if ended {
            entry.set(self.roster, false, now)?;
            entry.ended = true;
        } else {
            entry.last = now;
        }
        Ok(ended)
    }

    /// Drop all elapsed holds as one change. Keep the identity available
    /// for a future authorized wait while the exact command is alive.
    ///
    /// # Errors
    /// Rejects time reversal and stale roster observations before editing.
    pub fn expire(&mut self, now: Duration) -> Result<usize> {
        let mut expired = Vec::new();
        for entry in self
            .commands
            .steps
            .values_mut()
            .filter(|entry| entry.job.item.awaited)
        {
            entry.check(self.roster, now)?;
            if now.saturating_sub(entry.last) >= self.commands.silence {
                expired.push(entry);
            }
        }
        let count = expired.len();
        for entry in expired {
            entry.set(self.roster, false, now)?;
        }
        Ok(count)
    }
}
