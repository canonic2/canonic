//! Rebuild pending notices from the host's authorized provider history.
use super::{BTreeMap, BTreeSet, Job, Phase, Result, Roster, Run, busy, stale};
use crate::dispatch::runs::Source;

/// The host reconciles every attempt for the run, including any attempt
/// replaced by steering. Acknowledgements refer to the complete notice set.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Prompt {
    /// No attempt delivered notices, including a confirmed dropped prompt.
    Unsent,
    /// A completed provider turn confirms the notices were delivered.
    Delivered,
    /// Resolve a possible send before considering another prompt.
    Uncertain,
    /// Compaction never carries or acknowledges a notice.
    Compaction,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Event {
    pub run: Run,
    /// Use completion order for resumed queues. An unfinished run sorts
    /// after completed runs. Ordinals break ties.
    pub completed_at: Option<u64>,
    pub prompt: Prompt,
}

impl Event {
    fn order(self) -> (bool, u64, u64) {
        (
            self.completed_at.is_none(),
            self.completed_at.unwrap_or_default(),
            self.run.ordinal,
        )
    }
}

type History<'a> = BTreeMap<u64, &'a Event>;

type Order = (bool, u64, u64);

#[derive(Clone, Copy, Default)]
struct Receipts {
    delivered: Option<Order>,
    uncertain: Option<Order>,
}

impl Receipts {
    fn record(&mut self, event: Event) {
        match event.prompt {
            Prompt::Delivered => self.delivered = self.delivered.max(Some(event.order())),
            Prompt::Uncertain => self.uncertain = self.uncertain.max(Some(event.order())),
            Prompt::Unsent | Prompt::Compaction => {}
        }
    }

    fn pending(&self, source: Order) -> Result<bool> {
        if self.delivered > Some(source) {
            return Ok(false);
        }
        if self.uncertain > Some(source) {
            return Err(busy());
        }
        Ok(true)
    }
}

fn ancestors(history: &History<'_>, target: &Event) -> Result<Option<BTreeSet<u64>>> {
    let mut chain = BTreeSet::new();
    let mut current = target;
    while let Source::Continuation(previous) = current.run.source {
        if previous >= current.run.ordinal || !chain.insert(previous) {
            return Err(stale());
        }
        current = history.get(&previous).ok_or_else(stale)?;
        if current.run.session != target.run.session || current.run.phase == Phase::RolledBack {
            return Err(stale());
        }
        match current.prompt {
            Prompt::Delivered => break,
            Prompt::Uncertain => return Err(busy()),
            Prompt::Unsent | Prompt::Compaction => {}
        }
    }
    Ok((!chain.is_empty()).then_some(chain))
}

impl Roster {
    /// Return approved work identities to describe to the active turn. The
    /// application renders any message and records delivery in its own log.
    /// A continuation takes only losses from its own uninterrupted chain.
    /// Supply the full thread history again after a rollback or a restart.
    ///
    /// # Errors
    /// Rejects conflicting event IDs, missing sources, cross-session
    /// continuations, inactive targets and unresolved deliveries.
    pub fn pending(&self, events: &[Event], target: u64) -> Result<Vec<&Job>> {
        let history: History<'_> = events.iter().map(|e| (e.run.ordinal, e)).collect();
        let current = history.get(&target).ok_or_else(stale)?;
        if events.len() != history.len()
            || current.run.session != self.session
            || current.run.phase != Phase::Active
        {
            return Err(stale());
        }
        match current.prompt {
            Prompt::Compaction | Prompt::Delivered => return Ok(Vec::new()),
            Prompt::Uncertain => return Err(busy()),
            Prompt::Unsent => {}
        }
        let chain = ancestors(&history, current)?;
        let mut shared = Receipts::default();
        let mut continued = BTreeMap::<u64, Receipts>::new();
        for event in events {
            if event.run.session != self.session
                || event.order() >= current.order()
                || matches!(
                    event.run.phase,
                    Phase::RolledBack | Phase::CancelledBeforeStart | Phase::Held | Phase::Queued
                )
            {
                continue;
            }
            if matches!(event.prompt, Prompt::Delivered | Prompt::Uncertain) {
                if let Some(ids) = ancestors(&history, event)? {
                    for id in ids {
                        continued.entry(id).or_default().record(*event);
                    }
                } else {
                    shared.record(*event);
                }
            }
        }
        let mut pending = Vec::new();
        for job in self.jobs.values() {
            let Some(loss) = job.loss else { continue };
            let source = history.get(&loss.recorded_on).ok_or_else(stale)?;
            let owner = history.get(&job.owner).ok_or_else(stale)?;
            if source.run.session != self.session || owner.run.session != self.session {
                return Err(stale());
            }
            if source.run.phase == Phase::RolledBack
                || owner.run.phase == Phase::RolledBack
                || source.order() >= current.order()
                || chain
                    .as_ref()
                    .is_some_and(|c| !c.contains(&loss.recorded_on))
            {
                continue;
            }
            let mut receipts = shared;
            if let Some(specific) = continued.get(&loss.recorded_on) {
                receipts.delivered = receipts.delivered.max(specific.delivered);
                receipts.uncertain = receipts.uncertain.max(specific.uncertain);
            }
            if !receipts.pending(source.order())? {
                continue;
            }
            pending.push((source.order(), job));
        }
        pending.sort_by_key(|(order, _)| *order);
        Ok(pending.into_iter().map(|(_, job)| job).collect())
    }
}
