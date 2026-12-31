//! Interrupt the first root turn of a revoked launch, even if it starts
//! late. Keep one watch per attempt on the original authorized connection.
//! The host owns durable stop intent, serialization, time and all writes.
use super::stale;
use crate::relay::Result;
use std::{
    sync::Arc,
    time::{Duration, Instant},
};

/// The host chooses whether a definite refusal can be retried.
#[derive(Clone, Copy, Default)]
pub struct Policy {
    pub retries: u32,
    pub delay: Duration,
}

impl Policy {
    /// Two further attempts at fifteen-second intervals.
    #[must_use]
    pub const fn t3() -> Self {
        Self {
            retries: 2,
            delay: Duration::from_secs(15),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Reason {
    /// A newer steer took over. Never restart the runtime for this.
    Superseded,
    /// A recorded stop. Only allow a restart with exclusive ownership.
    Stop { restart: bool },
}

#[derive(Clone, Copy)]
pub struct Target<'a> {
    pub attempt: u64,
    pub thread: &'a str,
    pub turn: &'a str,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    /// Waiting for prompt acceptance, a root ID or host authorization.
    Pending,
    Sending,
    RetryAt(Instant),
    Exhausted,
    Uncertain,
    /// The interrupt succeeded. Still wait for a terminal observation.
    Acknowledged,
    /// The original prompt was rejected.
    Refused,
    Completed,
}

#[derive(Clone, Copy)]
pub enum Reply {
    Acknowledged,
    /// Retry only when the host knows the request was not applied.
    Retryable,
    Uncertain,
}

struct Call {
    thread: String,
    turn: String,
    reason: Reason,
}

/// Keep with one outbound request until its reply. Never replay on loss.
pub struct Request(Arc<Call>);

impl Request {
    #[must_use]
    pub fn thread(&self) -> &str {
        &self.0.thread
    }

    #[must_use]
    pub fn turn(&self) -> &str {
        &self.0.turn
    }

    #[must_use]
    pub fn restart(&self) -> bool {
        matches!(self.0.reason, Reason::Stop { restart: true })
    }
}

pub struct Watch {
    attempt: u64,
    thread: String,
    turn: Option<String>,
    accepted: bool,
    policy: Policy,
    status: Status,
    pending: Option<Arc<Call>>,
}

fn valid(id: &str) -> bool {
    !id.trim().is_empty() && !id.contains(char::is_control)
}

impl Watch {
    /// # Errors
    /// Rejects a blank thread ID or control characters.
    pub fn new(attempt: u64, thread: &str, policy: Policy) -> Result<Self> {
        if !valid(thread) {
            return Err(stale());
        }
        Ok(Self {
            attempt,
            thread: thread.into(),
            turn: None,
            accepted: false,
            policy,
            status: Status::Pending,
            pending: None,
        })
    }

    #[must_use]
    pub fn status(&self) -> Status {
        self.status
    }

    /// First correlated root turn, including after settlement.
    #[must_use]
    pub fn target(&self) -> Option<Target<'_>> {
        Some(Target {
            attempt: self.attempt,
            thread: &self.thread,
            turn: self.turn.as_deref()?,
        })
    }

    /// Report the original send's definitive outcome, even if a provider
    /// event arrived first. Leave ambiguous sends unresolved.
    ///
    /// # Errors
    /// Rejects unrelated or duplicate receipts.
    pub fn prompt(&mut self, attempt: u64, accepted: bool) -> Result<()> {
        if self.attempt != attempt
            || self.accepted
            || self.status == Status::Refused
            || (!accepted && self.status == Status::Completed)
        {
            return Err(stale());
        }
        self.accepted = accepted;
        if !accepted {
            self.status = Status::Refused;
        }
        Ok(())
    }

    /// Supply only root events attributed to this launch. A terminal
    /// observation wins even when it arrives before the start receipt.
    ///
    /// # Errors
    /// Rejects unrelated attempts, threads and later turns.
    pub fn observe(&mut self, target: Target<'_>, terminal: bool) -> Result<()> {
        if target.attempt != self.attempt
            || target.thread != self.thread
            || !valid(target.turn)
            || self.turn.as_deref().is_some_and(|id| id != target.turn)
            || self.status == Status::Refused
        {
            return Err(stale());
        }
        self.turn.get_or_insert_with(|| target.turn.into());
        if terminal {
            self.pending = None;
            self.status = Status::Completed;
        }
        Ok(())
    }

    /// Under the same lock as turn ingestion and stop, reread the current
    /// ownership and reason. Return `None` for a live owner or if the exact
    /// target is no longer safe. Send immediately under that serialization.
    ///
    /// # Errors
    /// An ownership read failure leaves the claim available.
    pub fn claim(
        &mut self,
        now: Instant,
        authorize: impl FnOnce(Target<'_>) -> Result<Option<Reason>>,
    ) -> Result<Option<Request>> {
        let due = self.status == Status::Pending
            || matches!(self.status, Status::RetryAt(time) if now >= time);
        let Some(target) = self.target().filter(|_| self.accepted && due) else {
            return Ok(None);
        };
        let Some(reason) = authorize(target)? else {
            return Ok(None);
        };
        let call = Arc::new(Call {
            thread: self.thread.clone(),
            turn: target.turn.into(),
            reason,
        });
        self.status = Status::Sending;
        self.pending = Some(Arc::clone(&call));
        Ok(Some(Request(call)))
    }

    /// True only for this watch's current interrupt.
    #[must_use]
    pub fn pending(&self, request: &Request) -> bool {
        self.pending
            .as_ref()
            .is_some_and(|call| Arc::ptr_eq(call, &request.0))
    }

    /// A completion received first invalidates all remaining replies.
    ///
    /// # Errors
    /// Rejects stale or foreign requests without consuming an active claim.
    pub fn resolve(&mut self, request: &Request, reply: Reply, now: Instant) -> Result<()> {
        if !self.pending(request) {
            return Err(stale());
        }
        self.pending = None;
        self.status = match reply {
            Reply::Acknowledged => Status::Acknowledged,
            Reply::Uncertain => Status::Uncertain,
            Reply::Retryable if self.policy.retries == 0 => Status::Exhausted,
            Reply::Retryable => {
                self.policy.retries -= 1;
                now.checked_add(self.policy.delay)
                    .map_or(Status::Exhausted, Status::RetryAt)
            }
        };
        Ok(())
    }
}
