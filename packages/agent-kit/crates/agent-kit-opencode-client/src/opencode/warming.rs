//! Explicit idle cache warming. No timers, requests, model responses or
//! durable session updates are owned by the scheduler.
mod options;
pub(super) use options::lifetime;
pub use options::{Choice, PRESET, resolve, resolve_for};

use std::{sync::Arc, time::Duration};

#[derive(Clone, Copy, PartialEq, Eq, Debug, thiserror::Error)]
pub enum Error {
    #[error("invalid warming schedule")]
    Timing,
    #[error("a reviewed warming prompt is required")]
    Prompt,
    #[error("stale warming request")]
    Stale,
    #[error("could not prepare transient warming input")]
    Request,
}

/// Resolved timing and host-approved prompt for one current route.
pub struct Plan {
    prompt: String,
    interval: Duration,
    window: Duration,
    ttl: Option<Duration>,
    expire_idle: bool,
}

impl Plan {
    #[must_use]
    pub fn prompt(&self) -> &str {
        &self.prompt
    }
    #[must_use]
    pub fn interval(&self) -> Duration {
        self.interval
    }
    #[must_use]
    pub fn window(&self) -> Duration {
        self.window
    }

    /// Maximum age of a send while waiting for a busy session. Unknown
    /// cache lifetimes allow at least the configured interval.
    #[must_use]
    pub fn busy_limit(&self) -> Duration {
        self.ttl
            .unwrap_or_else(|| self.interval.max(Duration::from_mins(5)))
    }

    /// Keep one scheduler per session and model binding. Discard on
    /// account, policy, configuration or route changes.
    #[must_use]
    pub fn schedule(self) -> Schedule {
        Schedule {
            plan: self,
            activity: None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Session {
    Primary,
    Subagent,
    Archived,
}

/// What the host should do with a native lifecycle notification.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reaction {
    Ignore,
    /// An ordinary request ended. Recheck the current busy state.
    Wake,
    /// Drop cached model decisions before resolving the next plan.
    Refresh,
    /// Cancel any in-flight warming transport for this binding.
    Stopped,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Next {
    Inactive,
    At(Duration),
    Busy,
    Ready,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    Unreported,
    Usage { read: u64, written: u64 },
    Failed,
}

impl Outcome {
    /// Read a normalized token usage object or a Messages usage record.
    /// A missing count cannot prove a cache miss.
    #[must_use]
    pub fn usage(value: &serde_json::Value) -> Self {
        let value = value.get("tokens").unwrap_or(value);
        let (read, written) = if let Some(cache) = value.get("cache") {
            (&cache["read"], &cache["write"])
        } else {
            (
                &value["cache_read_input_tokens"],
                &value["cache_creation_input_tokens"],
            )
        };
        match (read.as_u64(), written.as_u64()) {
            (Some(read), Some(written)) => Self::Usage { read, written },
            _ => Self::Unreported,
        }
    }
}

pub struct Ticket(Arc<()>);

struct Activity {
    ordinary: Duration,
    last: Duration,
    observed: Duration,
    waiting: bool,
    flight: Option<Arc<()>>,
}

pub struct Schedule {
    plan: Plan,
    activity: Option<Activity>,
}

impl Schedule {
    /// Process events for one session on the bound location service.
    /// A move also reaches the destination, which may have restarted
    /// warming already. Compare both its directory and workspace ID.
    ///
    /// # Errors
    /// An invalid relevant move stops this schedule. Reopen the session
    /// and verify the binding before resuming.
    pub fn event(
        &mut self,
        session: &str,
        location: &serde_json::Value,
        event: &serde_json::Value,
    ) -> Result<Reaction, super::api::Error> {
        match event["type"].as_str().unwrap_or_default() {
            "config.updated" | "model.updated" | "provider.updated" => Ok(Reaction::Refresh),
            _ if event["data"]["sessionID"] != session => Ok(Reaction::Ignore),
            "session.moved" => {
                let here = super::api::session::Move::from_event(event)
                    .and_then(|destination| destination.arrives_at(location));
                if matches!(here, Ok(true)) {
                    return Ok(Reaction::Ignore);
                }
                self.stop();
                here.map(|_| Reaction::Stopped)
            }
            "session.archived" | "session.deleted" | "session.execution.failed" => {
                self.stop();
                Ok(Reaction::Stopped)
            }
            "session.step.streamed"
            | "session.step.failed"
            | "session.compaction.ended"
            | "session.compaction.failed"
            | "session.execution.succeeded"
            | "session.execution.interrupted" => Ok(Reaction::Wake),
            _ => Ok(Reaction::Ignore),
        }
    }

    /// Record a normal request at send time, including a compaction.
    /// Previous warming receipts no longer apply.
    pub fn sent(&mut self, now: Duration, session: Session) {
        self.activity = (session == Session::Primary).then_some(Activity {
            ordinary: now,
            last: now,
            observed: now,
            waiting: false,
            flight: None,
        });
    }

    /// Observe the message list from a native context, compaction or
    /// generation hook for this session. A single matching user text part
    /// identifies the keep-alive. It must not restart its own window or
    /// invalidate a reservation. Use [`Self::sent`] for known ordinary calls.
    pub fn observe(&mut self, now: Duration, session: Session, messages: &[serde_json::Value]) {
        if session == Session::Primary
            && let Some(last) = messages.last()
            && last["role"] == "user"
            && let Some([part]) = last["content"].as_array().map(Vec::as_slice)
            && part["type"] == "text"
            && part["text"] == self.plan.prompt()
        {
            return;
        }
        self.sent(now, session);
    }

    /// After a due check reports a busy model, wake when that request
    /// ends or at this deadline, whichever comes first.
    #[must_use]
    pub fn wait_deadline(&self) -> Option<Duration> {
        let activity = self.activity.as_ref().filter(|a| a.waiting)?;
        Some(
            activity
                .last
                .saturating_add(self.plan.busy_limit())
                .min(activity.ordinary.saturating_add(self.plan.window)),
        )
    }

    /// Stop on archive, logout, permission withdrawal or route change.
    /// Cancel any outstanding transport in the host as well.
    pub fn stop(&mut self) {
        self.activity = None;
    }

    /// The host reports any in-progress model or compaction work. Check
    /// again when that work finishes. A missed window stays closed until sent.
    pub fn next(&mut self, now: Duration, busy: bool) -> Next {
        let Some(activity) = &mut self.activity else {
            return Next::Inactive;
        };
        if now < activity.observed {
            self.stop();
            return Next::Inactive;
        }
        activity.observed = now;
        let age = now.saturating_sub(activity.last);
        if now.saturating_sub(activity.ordinary) >= self.plan.window
            || (self.plan.expire_idle && self.plan.ttl.is_some_and(|ttl| age >= ttl))
        {
            self.stop();
            return Next::Inactive;
        }
        if activity.flight.is_some() {
            return Next::Busy;
        }
        if age < self.plan.interval {
            let deadline = activity.last.saturating_add(self.plan.interval);
            let end = activity.ordinary.saturating_add(self.plan.window);
            return Next::At(deadline.min(end));
        }
        if (busy || activity.waiting) && age >= self.plan.busy_limit() {
            self.stop();
            return Next::Inactive;
        }
        activity.waiting = busy;
        if busy { Next::Busy } else { Next::Ready }
    }

    /// Reserve exactly one attempt immediately before dispatch. A reservation
    /// restarts only the interval. Finish with an outcome even on failure.
    pub fn begin(&mut self, now: Duration, busy: bool) -> Option<Ticket> {
        if self.next(now, busy) != Next::Ready {
            return None;
        }
        let activity = self.activity.as_mut()?;
        activity.last = now;
        let id = Arc::new(());
        activity.flight = Some(id.clone());
        Some(Ticket(id))
    }

    /// Inspect the transient prompt for the current reservation.
    ///
    /// # Errors
    /// Rejects foreign or invalidated reservations.
    pub fn prompt(&self, ticket: &Ticket) -> Result<&str, Error> {
        if self
            .activity
            .as_ref()
            .and_then(|a| a.flight.as_ref())
            .is_some_and(|id| Arc::ptr_eq(id, &ticket.0))
        {
            Ok(self.plan.prompt())
        } else {
            Err(Error::Stale)
        }
    }

    /// Record only cache accounting, discarding text and any tool proposals.
    /// A confirmed cache miss stops warming until new activity.
    ///
    /// # Errors
    /// Refuses stale or foreign receipts without changing the current flight.
    pub fn finish(&mut self, ticket: Ticket, result: Outcome) -> Result<(), Error> {
        self.prompt(&ticket)?;
        drop(ticket);
        if matches!(result,Outcome::Usage{read,written} if read < written) {
            self.stop();
        } else if let Some(activity) = &mut self.activity {
            activity.flight = None;
        }
        Ok(())
    }

    /// Perform a single host-authorized private request if due. The host
    /// returns only usage or a failure, never response text or tool calls.
    /// Use begin and finish separately for an asynchronous transport.
    ///
    /// # Errors
    /// Refuses invalid transient requests without calling the transport.
    #[cfg(feature = "sessions")]
    pub fn run_once(
        &mut self,
        now: Duration,
        busy: bool,
        context: &crate::sessions::inference::Request,
        send: impl FnOnce(&serde_json::Value) -> Outcome,
    ) -> Result<Option<Outcome>, Error> {
        let Some(ticket) = self.begin(now, busy) else {
            return Ok(None);
        };
        let request = self.body(&ticket, context);
        let result = request.as_ref().map_or(Outcome::Failed, send);
        self.finish(ticket, result)?;
        request.map(|_| Some(result))
    }

    /// Clone the caller's current context and append only the approved
    /// transient message. Reauthorize the resulting private request. Do not
    /// dispatch tools or append the response to session history.
    ///
    /// # Errors
    /// Rejects stale tickets and incomplete or oversized requests.
    #[cfg(feature = "sessions")]
    pub fn body(
        &self,
        ticket: &Ticket,
        context: &crate::sessions::inference::Request,
    ) -> Result<serde_json::Value, Error> {
        use crate::sessions::{inference::Format, messages::MAX_BODY};
        use serde_json::json;
        let prompt = self.prompt(ticket)?;
        let mut body = context.body().clone();
        let (field, message) = match context.format() {
            Format::GenerateContent => {
                ("contents", json!({"role":"user","parts":[{"text":prompt}]}))
            }
            Format::Responses => ("input", json!({"role":"user","content":prompt})),
            Format::Messages | Format::ChatCompletions => {
                ("messages", json!({"role":"user","content":prompt}))
            }
        };
        body[field]
            .as_array_mut()
            .ok_or(Error::Request)?
            .push(message);
        if serde_json::to_vec(&body).map_err(|_| Error::Request)?.len() > MAX_BODY {
            return Err(Error::Request);
        }
        Ok(body)
    }
}
