//! Reconcile the provider roster with pending work from turn history.
//! No command strings, tool payloads or provider errors are copied.
use super::{
    BTreeMap, Cause, Item, Job, MAX_JOBS, OnClose, Phase, Result, Roster, Run, stale, valid_id,
};

/// One pending command, dynamic tool, monitor or child from an authorized
/// turn. Use the initiating run and a reviewed label. Supply a native alias
/// only if its link to this item is established by the provider.
pub struct TurnItem<'a> {
    pub origin: Run,
    pub item: &'a Item,
    pub native_id: Option<&'a str>,
}

impl Roster {
    /// Rebuild one private session on restart or provider exit. An item
    /// and its native ID name a single job. The existing roster key and
    /// label win. A wait on either side holds the original run.
    ///
    /// Collect exit evidence first. The callback receives each live job
    /// once and should not have side effects. Commit the updated roster
    /// with its run state before delivering notices. Prior losses cannot
    /// be revived by repeated history.
    ///
    /// # Errors
    /// Refuses foreign or unstarted work, ambiguous aliases, incompatible
    /// owners, excess entries and failed observations without editing.
    pub fn reconcile(
        &mut self,
        cause: Cause,
        items: &[TurnItem<'_>],
        mut decide: impl FnMut(&Job) -> Result<OnClose>,
    ) -> Result<()> {
        if items.len() > MAX_JOBS {
            return Err(stale());
        }
        let mut next = self.clone();
        if !items.is_empty() {
            next.merge_turns(items)?;
        }
        let mut changes = Vec::new();
        for job in next.jobs().filter(|job| job.loss.is_none()) {
            match decide(job)? {
                OnClose::Retain => {}
                OnClose::Finished => changes.push((job.item.id.clone(), None)),
                OnClose::Lost(run) => changes.push((job.item.id.clone(), Some(run))),
            }
        }
        for (id, loss) in changes {
            if let Some(run) = loss {
                next.lost(&id, run, cause)?;
            } else {
                next.jobs.remove(&id);
            }
        }
        self.jobs = next.jobs;
        Ok(())
    }

    fn merge_turns(&mut self, items: &[TurnItem<'_>]) -> Result<()> {
        // Resolve aliases before inserting anything. One item cannot
        // refer to two native calls, nor can an ID form a chain.
        let mut aliases = BTreeMap::new();
        for item in items {
            let id = item.item.id.as_str();
            if item.origin.session != self.session
                || !matches!(
                    item.origin.phase,
                    Phase::Active | Phase::Waiting | Phase::Terminal | Phase::Interrupted
                )
                || !item.item.valid()
            {
                return Err(stale());
            }
            if let Some(native) = item.native_id
                && (!valid_id(native)
                    || aliases
                        .insert(id, native)
                        .is_some_and(|other| other != native))
            {
                return Err(stale());
            }
        }
        let mut keys = BTreeMap::new();
        for (&id, &native) in &aliases {
            if aliases.get(native).is_some_and(|&alias| alias != native) {
                return Err(stale());
            }
            for candidate in [native, id] {
                if self.jobs.contains_key(candidate)
                    && keys
                        .insert(native, candidate)
                        .is_some_and(|key| key != candidate)
                {
                    return Err(stale());
                }
            }
        }
        for item in items {
            let id = item.item.id.as_str();
            let native = aliases.get(id).copied().unwrap_or(id);
            let key = keys.get(native).copied().unwrap_or(native);
            if let Some(job) = self.jobs.get_mut(key) {
                if job.owner != item.origin.ordinal || job.item.kind != item.item.kind {
                    return Err(stale());
                }
                if job.loss.is_none() {
                    job.item.awaited |= item.item.awaited;
                }
            } else {
                let job = Job {
                    owner: item.origin.ordinal,
                    item: Item {
                        id: key.to_owned(),
                        kind: item.item.kind,
                        label: item.item.label.clone(),
                        awaited: item.item.awaited,
                    },
                    loss: None,
                };
                if self.jobs.len() >= MAX_JOBS {
                    return Err(stale());
                }
                self.jobs.insert(key.to_owned(), job);
            }
        }
        Ok(())
    }
}
