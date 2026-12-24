//! Recover a background child without replaying the initiating prompt.
//! Keep the notification identity, resume budget and selection cursor
//! together in the host's private, server-scoped journal.
use super::completion::{Policy, Round};
use super::{Error, Value, current, identifier};
use serde::{Deserialize, Serialize};

/// The embedding app confirms active execution and durable suspension
/// separately from the session's busy and idle timestamps.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Activity {
    Active,
    Suspended,
    Idle,
}

pub struct Snapshot<'a> {
    /// Only use None for confirmed deletion. Propagate transport errors.
    pub parent: Option<&'a Value>,
    pub child: Option<&'a Value>,
    pub generation: u64,
    /// The matching subagent job record, including its status.
    pub job: &'a Value,
    pub activity: Activity,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    /// A missing session leaves no valid delivery destination.
    Retire,
    /// Observe a live execution without acquiring a new claim.
    Observe,
    /// Restore the held job and run `Round::assess` on the current tree.
    Recheck,
    /// A fresh attempt has been reserved. Resume existing work only.
    Resume,
    /// Settle the job as failed under host policy.
    Exhausted,
    /// Reconcile the saved terminal report with its notification claim.
    /// An uncertain delivery must never trigger an automatic resend.
    Reconcile,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Recovery {
    round: Round,
    notification: String,
    attempts: u64,
}

impl Recovery {
    /// Native restart budget for callers choosing this preset.
    pub const OPENCODE_ATTEMPTS: u64 = 10;

    /// Save before starting the job. Keep the same identity across attempts.
    ///
    /// # Errors
    /// Rejects invalid parent message IDs.
    pub fn new(round: Round, notification: &str) -> Result<Self, Error> {
        if !identifier(notification, "msg_") {
            return Err(Error::Parameters);
        }
        Ok(Self {
            round,
            notification: notification.into(),
            attempts: 0,
        })
    }

    #[must_use]
    pub fn round(&self) -> &Round {
        &self.round
    }

    #[must_use]
    pub fn notification(&self) -> &str {
        &self.notification
    }

    #[must_use]
    pub fn attempts(&self) -> u64 {
        self.attempts
    }

    /// Recheck both sessions, job and generation under an exclusive lease.
    /// For a resume, atomically store the incremented checkpoint only if
    /// the previous count and generation are still current. On a lost
    /// acknowledgement reload the durable record before deciding again.
    /// Closing an ancestor or quietly cancelling takes priority over this
    /// recovery path. No prompt, network request or wakeup is issued.
    ///
    /// # Errors
    /// Refuses stale identities, changed ownership, a reverted parent,
    /// unknown job states and an unconfirmed attempt reservation.
    pub fn recover(
        &mut self,
        snapshot: &Snapshot<'_>,
        max_attempts: u64,
        reserve: impl FnOnce(&Self) -> bool,
    ) -> Result<Action, Error> {
        let job = snapshot.job;
        if !identifier(&self.notification, "msg_")
            || job["kind"] != "subagent"
            || job["sessionID"] != self.round.parent
            || job["childSessionID"] != self.round.child
            || job["id"] != self.round.child
            || snapshot.generation != self.round.generation
        {
            return Err(Error::Response);
        }
        let (Some(parent), Some(child)) = (snapshot.parent, snapshot.child) else {
            return Ok(Action::Retire);
        };
        if !current(parent)
            || parent["id"] != self.round.parent
            || parent["projectID"] != self.round.project
            || parent.get("revert").is_some()
        {
            return Err(Error::Response);
        }
        self.round.confirm(child, snapshot.generation)?;
        match job["status"].as_str() {
            Some("completed" | "cancelled" | "error") => return Ok(Action::Reconcile),
            Some("running") => {}
            _ => return Err(Error::Response),
        }
        if snapshot.activity == Activity::Active {
            return Ok(Action::Observe);
        }
        if snapshot.activity == Activity::Idle && self.round.policy == Policy::Join {
            return Ok(Action::Recheck);
        }
        if self.attempts >= max_attempts {
            return Ok(Action::Exhausted);
        }
        self.attempts += 1;
        if !reserve(self) {
            self.attempts -= 1;
            return Err(Error::Parameters);
        }
        Ok(Action::Resume)
    }
}
