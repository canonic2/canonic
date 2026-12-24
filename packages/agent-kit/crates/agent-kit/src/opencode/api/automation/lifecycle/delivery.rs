use super::{Calendar, Error, Expiry, Outcome, Record, Status, Value};

#[derive(Clone)]
pub enum Source {
    Manual,
    Scheduled,
    /// An authenticated message or position-only update.
    Event {
        cursor: Option<String>,
    },
}

/// A scheduling decision. Persist a separate exclusive claim before a
/// side effect. Keep this token with that claim until settlement.
pub struct Claim {
    record: Record,
    pub(super) source: Source,
    expiry: Expiry,
    now: u64,
}

#[derive(Clone, Copy)]
pub enum Failures {
    Reset,
    Count,
}

/// Omit `ran` for a skipped slot or a position update. A state of
/// `Some(Value::Null)` clears the stored value.
#[derive(Default)]
pub struct Completion {
    pub ran: Option<u64>,
    pub updated: Option<u64>,
    pub outcome: Option<Outcome>,
    pub failures: Option<Failures>,
    pub output: Option<String>,
    pub message: Option<String>,
    pub state: Option<Value>,
    pub done: bool,
}

impl Claim {
    #[must_use]
    pub fn due(&self) -> u64 {
        if matches!(self.source, Source::Scheduled) {
            self.record.next_due().unwrap_or(self.now)
        } else {
            self.now
        }
    }

    #[must_use]
    pub fn late(&self, threshold_ms: u64) -> bool {
        matches!(self.source, Source::Scheduled)
            && self.now.saturating_sub(self.due()) >= threshold_ms
    }

    /// Consecutive successful run number, starting at one.
    #[must_use]
    pub fn number(&self) -> u64 {
        self.record.count() + 1
    }

    #[must_use]
    pub fn record(&self) -> &Record {
        &self.record
    }
}

impl Record {
    /// Select eligible work at the host's clock. A manual timer run need
    /// not wait for its next scheduled slot. Never select a disabled
    /// watch until its retry clock. Process expiry first with `expire`.
    #[must_use]
    pub fn claim(&self, source: Source, now: u64, expiry: Expiry) -> Option<Claim> {
        if self.status() != Status::Active
            || expiry.elapsed(self.next_due(), now, self.0.expires_at)
            || self.count() == u64::MAX
        {
            return None;
        }
        let ready = self.0.retry_at.is_none_or(|retry| now >= retry);
        let allowed = match source {
            Source::Scheduled => ready && self.next_due().is_some_and(|due| due <= now),
            Source::Manual => {
                self.next_due().is_some() && !expiry.elapsed(None, now, self.0.expires_at)
            }
            Source::Event { .. } => ready && self.0.event_position.is_some(),
        };
        allowed.then(|| Claim {
            record: self.clone(),
            source,
            expiry,
            now,
        })
    }

    /// Settle against the most recent row, preserving concurrent edits
    /// to state and trigger. Never overwrite another run or a newer
    /// watch position. A completed action may settle while paused.
    ///
    /// # Errors
    /// Rejects stale claims, invalid clock readings and calendar failures.
    /// Apply the result with a compare-and-swap against this exact row.
    pub fn settle(
        &self,
        claim: &Claim,
        result: Completion,
        ended: u64,
        calendar: &mut Calendar<'_>,
    ) -> Result<Self, Error> {
        let before = &claim.record.0;
        let current = &self.0;
        let same = current.trigger == before.trigger;
        if current.id != before.id
            || current.project_id != before.project_id
            || current.directory != before.directory
            || current.session_id != before.session_id
            || current.time_created != before.time_created
            || current.run_count != before.run_count
            || current.status == Status::Done
            || (current.status == Status::Paused && result.ran.is_none())
            || (same
                && (current.next_due_at != before.next_due_at
                    || current.event_position != before.event_position))
            || ended < claim.now
            || result.ran.is_some_and(|at| at < claim.now || at > ended)
        {
            return Err(Error::Response);
        }
        let mut next = self.clone();
        next.hold(current.status);
        let row = &mut next.0;
        if let Some(value) = result.state
            && current.state == before.state
        {
            row.state = value;
        }
        if let Some(at) = result.ran {
            row.run_count = claim.number();
            row.last_run_at = Some(at);
        }
        if let Some(outcome) = result.outcome {
            row.last_outcome = Some(outcome);
        }
        if let Some(at) = result.updated {
            row.time_updated = at;
        }
        if let Some(failures) = result.failures {
            row.failures = match failures {
                Failures::Reset => 0,
                Failures::Count => row.failures.checked_add(1).ok_or(Error::Response)?,
            };
        }
        if result.output.is_some() {
            row.last_output = result.output;
        }
        if result.message.is_some() {
            row.last_message_id = result.message;
        }
        if same {
            if let (Source::Event { cursor }, Some(position)) =
                (&claim.source, &mut row.event_position)
            {
                position.cursor.clone_from(cursor);
            }
            if result.done {
                next.hold(Status::Done);
            } else if matches!(claim.source, Source::Scheduled) {
                next.advance(ended, claim.expiry, calendar)?;
            }
        }
        Ok(next)
    }
}
