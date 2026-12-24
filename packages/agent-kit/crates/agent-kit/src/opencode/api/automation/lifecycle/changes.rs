use super::{Calendar, Error, Expiry, Outcome, Record, Status};

/// The host resolves the new definition and approves all changes before
/// applying them. These flags distinguish omissions from explicit resets.
#[derive(Default, Clone, Copy)]
pub struct Edit {
    pub state: bool,
    pub expiry: bool,
}

impl Record {
    pub(super) fn hold(&mut self, status: Status) {
        self.0.status = status;
        self.0.retry_at = None;
        if status == Status::Done {
            self.0.next_due_at = None;
        }
    }

    pub(super) fn advance(
        &mut self,
        at: u64,
        expiry: Expiry,
        calendar: &mut Calendar<'_>,
    ) -> Result<(), Error> {
        let row = &mut self.0;
        let due = row.next_due_at.ok_or(Error::Parameters)?;
        if row.trigger["type"] == "at" {
            self.hold(Status::Done);
            return Ok(());
        }
        let next = calendar(&row.trigger, &row.tz, due, at)?;
        if next <= at || next <= due {
            return Err(Error::Parameters);
        }
        if expiry.beyond(next, row.expires_at) {
            self.hold(Status::Done);
        } else {
            row.next_due_at = Some(next);
        }
        Ok(())
    }

    /// Preserve the event position or timer slot. A failed authorization
    /// may supply a host-reviewed, private explanation.
    #[must_use]
    pub fn pause(&self, now: u64, failure: Option<&str>) -> Option<Self> {
        if self.0.status == Status::Done || (self.0.status == Status::Paused && failure.is_none()) {
            return None;
        }
        let mut next = self.clone();
        next.hold(Status::Paused);
        next.0.time_updated = now;
        if let Some(reason) = failure {
            next.0.last_outcome = Some(Outcome::Failed);
            next.0.last_output = Some(reason.into());
        }
        Some(next)
    }

    /// Run a missed one-shot once. Skip missed repeating slots, retaining
    /// interval phase. Preserve a paused watch's replay cursor.
    ///
    /// # Errors
    /// Rejects non-paused records or a non-advancing calendar.
    pub fn resume(
        &self,
        now: u64,
        expiry: Expiry,
        calendar: &mut Calendar<'_>,
    ) -> Result<Self, Error> {
        if self.0.status != Status::Paused {
            return Err(Error::Parameters);
        }
        let mut next = self.clone();
        next.0.failures = 0;
        next.0.time_updated = now;
        next.hold(Status::Active);
        if expiry.beyond(now, self.0.expires_at)
            || self
                .0
                .next_due_at
                .is_some_and(|at| expiry.beyond(at, self.0.expires_at))
        {
            next.hold(Status::Done);
        } else if self.0.trigger["type"] != "at" && self.0.next_due_at.is_some_and(|at| at <= now) {
            next.advance(now, expiry, calendar)?;
        }
        Ok(next)
    }

    /// Expire an active record. Watch expiry is exclusive even with
    /// timer grace. A grace interval is measured from the original slot.
    #[must_use]
    pub fn expire(&self, now: u64, expiry: Expiry) -> Option<Self> {
        if self.0.status != Status::Active
            || !expiry.elapsed(self.next_due(), now, self.0.expires_at)
        {
            return None;
        }
        let mut next = self.clone();
        next.hold(Status::Done);
        next.0.last_outcome = Some(Outcome::Expired);
        next.0.time_updated = now;
        Some(next)
    }

    /// Defer disabled work without consuming a run. Reset a watch's
    /// cursor so that re-enabling starts from the publisher's current head.
    #[must_use]
    pub fn defer(&self, count: u64, now: u64, retry_at: u64) -> Option<Self> {
        if self.0.status != Status::Active || count != self.count() || retry_at <= now {
            return None;
        }
        let mut next = self.clone();
        next.0.last_outcome = Some(Outcome::Disabled);
        next.0.retry_at = Some(retry_at);
        next.0.time_updated = now;
        if let Some(position) = &mut next.0.event_position {
            position.cursor = None;
        }
        Some(next)
    }

    /// Bind the revised definition to a previously reviewed identity.
    /// Replacing the trigger resets its position. Preserve pause and
    /// history. A one-shot remains done on an expiry-only change.
    ///
    /// # Errors
    /// Rejects a changed scope or an expiry before the first slot.
    pub fn edit(
        &self,
        replacement: &Self,
        changes: Edit,
        now: u64,
        expiry: Expiry,
    ) -> Result<Self, Error> {
        let old = &self.0;
        let new = &replacement.0;
        if old.id != new.id
            || old.project_id != new.project_id
            || old.directory != new.directory
            || old.session_id != new.session_id
            || (!changes.expiry && old.expires_at != new.expires_at)
        {
            return Err(Error::Parameters);
        }
        let mut updated = self.clone();
        let row = &mut updated.0;
        row.name.clone_from(&new.name);
        row.action.clone_from(&new.action);
        row.tz.clone_from(&new.tz);
        row.timeout.clone_from(&new.timeout);
        row.expires_at = new.expires_at;
        row.failures = 0;
        row.retry_at = None;
        row.time_updated = now;
        if changes.state {
            row.state.clone_from(&new.state);
        }
        let replaced = new.trigger != old.trigger;
        let reopen = old.status == Status::Done && changes.expiry && new.trigger["type"] != "at";
        if replaced || reopen {
            row.trigger.clone_from(&new.trigger);
            row.next_due_at = new.next_due_at;
            row.event_position = new.event_position.as_ref().map(|p| super::Position {
                agent: p.agent.clone(),
                cursor: None,
            });
            row.status = if row.next_due_at.is_none() && row.event_position.is_none() {
                Status::Done
            } else if old.status == Status::Paused {
                Status::Paused
            } else {
                Status::Active
            };
        } else if let (Some(position), Some(fresh)) = (&mut row.event_position, &new.event_position)
        {
            position.agent.clone_from(&fresh.agent);
        }
        if (replaced || changes.expiry)
            && expiry.beyond(row.next_due_at.unwrap_or(now), row.expires_at)
        {
            return Err(Error::Parameters);
        }
        Ok(updated)
    }

    /// Record a shell outcome after its earlier admission. Ignore stale
    /// results after pause or a later run.
    #[must_use]
    pub fn note(
        &self,
        count: u64,
        now: u64,
        outcome: Outcome,
        output: Option<&str>,
    ) -> Option<Self> {
        if count != self.count() || self.status() == Status::Paused {
            return None;
        }
        let mut next = self.clone();
        next.0.last_outcome = Some(outcome);
        next.0.last_output = output.map(str::to_owned);
        next.0.time_updated = now;
        Some(next)
    }
}
