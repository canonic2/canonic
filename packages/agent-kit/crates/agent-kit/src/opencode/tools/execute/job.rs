//! Foreground scheduling and recovery for explicitly admitted Code Mode jobs.
//! Use one handle per invocation, including direct shell calls in full mode.
//! The host owns the job store and notification claims.
use super::{Cancel, Duration, Error, Instant, Value, json};
use crate::opencode::api::session::{Input, Session, Submission};
use std::thread::{self, JoinHandle};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Reason {
    Requested,
    Manual,
    Timeout,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Wait {
    Foreground {
        until: Instant,
    },
    Background {
        reason: Reason,
        awaiting_permission: bool,
    },
}

/// Correlation with the originating tool call. Keep the script's own
/// timeout and the host's execution deadline independent of this timer.
pub struct Job {
    session: String,
    id: String,
    call: String,
    interval: Duration,
    last: Instant,
    until: Instant,
    reason: Option<Reason>,
}

fn suffix(id: &str) -> Result<&str, Error> {
    id.strip_prefix("cm_")
        .or_else(|| id.strip_prefix("cmr_"))
        .filter(|v| {
            !v.is_empty()
                && v.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
        })
        .ok_or(Error::Input)
}

impl Job {
    /// Use zero to request immediate background execution. The host
    /// verifies that the session and job IDs belong to this invocation.
    ///
    /// # Errors
    /// Rejects missing identities and unrepresentable deadlines.
    pub fn new(
        session: &str,
        id: &str,
        call: &str,
        now: Instant,
        interval: Duration,
    ) -> Result<Self, Error> {
        crate::opencode::workers::child_id(session).map_err(|_| Error::Input)?;
        suffix(id)?;
        if call.trim().is_empty() || call.chars().any(char::is_control) {
            return Err(Error::Input);
        }
        Ok(Self {
            session: session.into(),
            id: id.into(),
            call: call.into(),
            interval,
            last: now,
            until: now.checked_add(interval).ok_or(Error::Limit)?,
            reason: interval.is_zero().then_some(Reason::Requested),
        })
    }

    /// Inspect the original direct shell input before schema repair.
    /// The shell execution timeout belongs to the separate shell plan.
    ///
    /// # Errors
    /// Refuses an invalid background flag or invalid job parameters.
    pub fn shell(
        session: &str,
        id: &str,
        call: &str,
        now: Instant,
        window: Duration,
        original: &Value,
    ) -> Result<Self, Error> {
        let fields = original.as_object().ok_or(Error::Input)?;
        let wait = match fields.get("background") {
            Some(Value::Bool(true)) => Duration::ZERO,
            None | Some(Value::Bool(false)) => window,
            _ => return Err(Error::Input),
        };
        Self::new(session, id, call, now, wait)
    }

    /// Poll with a current, authorized list of permission requests.
    /// At expiry a matching source renews the foreground window.
    /// Manual backgrounding is independent of outstanding approvals.
    ///
    /// # Errors
    /// Refuses a clock regression or timer overflow.
    pub fn poll(
        &mut self,
        now: Instant,
        manual: bool,
        permissions: &[Value],
    ) -> Result<Wait, Error> {
        if now < self.last {
            return Err(Error::Input);
        }
        self.last = now;
        let awaiting_permission = permissions
            .iter()
            .any(|row| row["sessionID"] == self.session && row["source"]["id"] == self.call);
        if self.reason.is_none() {
            if manual {
                self.reason = Some(Reason::Manual);
            } else if now >= self.until {
                if awaiting_permission {
                    self.until = now.checked_add(self.interval).ok_or(Error::Limit)?;
                } else {
                    self.reason = Some(Reason::Timeout);
                }
            }
        }
        Ok(match self.reason {
            Some(reason) => Wait::Background {
                reason,
                awaiting_permission,
            },
            None => Wait::Foreground { until: self.until },
        })
    }

    /// Start an approved backend on a dedicated thread. Use an isolated
    /// process for untrusted code. Pass the supplied cancellation signal
    /// into execution and honor it while waiting on host operations.
    ///
    /// # Errors
    /// Returns an error if the worker cannot start.
    pub fn start<T: Send + 'static>(
        self,
        work: impl FnOnce(Cancel) -> Result<T, Error> + Send + 'static,
    ) -> Result<Running<T>, Error> {
        let cancel = Cancel::default();
        let signal = cancel.clone();
        let thread = thread::Builder::new()
            .spawn(move || work(signal))
            .map_err(|_| Error::Backend)?;
        Ok(Running {
            job: self,
            cancel,
            thread: Some(thread),
        })
    }

    /// The initial background request or the first confirmed transition.
    #[must_use]
    pub fn reason(&self) -> Option<Reason> {
        self.reason
    }

    /// Snapshot only after the job has moved to the background. Store
    /// the result in the application's private ledger before handing off.
    ///
    /// # Errors
    /// Refuses a foreground job.
    pub fn recovery(&self) -> Result<Background, Error> {
        self.reason.ok_or(Error::Conflict)?;
        Background::new(&self.session, &self.id)
    }
}

/// Keep this handle when switching to background execution. A background
/// result is collected by the same owner. Dropping it requests cancellation.
#[must_use]
pub struct Running<T> {
    job: Job,
    cancel: Cancel,
    thread: Option<JoinHandle<Result<T, Error>>>,
}

pub enum Event<T> {
    Waiting(Wait),
    Finished(Result<T, Error>),
}

impl<T> Running<T> {
    #[must_use]
    pub fn job(&self) -> &Job {
        &self.job
    }

    /// Collect completion exactly once. A previously requested background
    /// start can finish before the first poll. Inspect the job's recovery
    /// record when deciding where to deliver its output.
    ///
    /// # Errors
    /// Refuses an already collected worker and invalid timer updates.
    pub fn poll(
        &mut self,
        now: Instant,
        manual: bool,
        permissions: &[Value],
    ) -> Result<Event<T>, Error> {
        if self.thread.as_ref().ok_or(Error::Conflict)?.is_finished() {
            Ok(Event::Finished(self.collect()?))
        } else {
            self.job.poll(now, manual, permissions).map(Event::Waiting)
        }
    }

    pub fn cancel(&self) {
        self.cancel.stop();
    }

    fn collect(&mut self) -> Result<Result<T, Error>, Error> {
        self.thread
            .take()
            .ok_or(Error::Conflict)?
            .join()
            .map_err(|_| Error::Backend)
    }

    /// Wait for a cooperative backend to release its resources.
    ///
    /// # Errors
    /// Propagates execution failure or a previously collected result.
    pub fn finish(mut self) -> Result<T, Error> {
        self.collect()?
    }
}

impl<T> Drop for Running<T> {
    fn drop(&mut self) {
        if self.thread.is_some() {
            self.cancel.stop();
        }
    }
}

pub struct Background {
    session: String,
    job: String,
    notification: String,
}

impl Background {
    fn new(session: &str, id: &str) -> Result<Self, Error> {
        crate::opencode::workers::child_id(session).map_err(|_| Error::Input)?;
        Ok(Self {
            session: session.into(),
            job: id.into(),
            notification: format!("msg_{}", suffix(id)?),
        })
    }

    #[must_use]
    pub fn record(&self) -> Value {
        json!({"id":self.job,"notificationID":self.notification,
            "recovery":{"kind":"codemode","sessionID":self.session,"jobID":self.job}})
    }

    /// Confirm the complete identity against trusted state before continuing
    /// a saved run. Reopening a record never executes its script.
    ///
    /// # Errors
    /// Refuses another owner, kind, job or message ID.
    pub fn restore(session: &str, id: &str, record: &Value) -> Result<Self, Error> {
        let expected = Self::new(session, id)?;
        if expected.record() != *record {
            return Err(Error::Target);
        }
        Ok(expected)
    }

    /// Prepare a synthetic input for a confirmed terminal job, using only
    /// the host's reviewed text. For a stale running record set `restarted`
    /// only after checking that no live worker or saved run owns the job.
    /// Suppress notices for closed workers and stopping sessions in the host.
    ///
    /// # Errors
    /// Rejects mismatched job listings and unconfirmed terminal states.
    pub fn notice(
        &self,
        row: &Value,
        restarted: bool,
        text: &str,
        resume: bool,
    ) -> Result<Value, Error> {
        if row["kind"] != "codemode" || row["id"] != self.job || row["sessionID"] != self.session {
            return Err(Error::Target);
        }
        let state = match row["status"].as_str() {
            Some("running") if restarted => "cancelled",
            Some(state @ ("completed" | "cancelled" | "error")) => state,
            _ => return Err(Error::Input),
        };
        Ok(json!({"id":self.notification,"text":text,"resume":resume,
            "metadata":{"source":"codemode","jobID":self.job,"state":state}}))
    }

    /// Bind a reviewed notice to the original session before claiming it
    /// with the host's journal. Keep the same server and principal.
    ///
    /// # Errors
    /// Refuses another session, incomplete jobs and incompatible routes.
    pub fn submission(
        &self,
        session: &Session<'_>,
        row: &Value,
        restarted: bool,
        text: &str,
        resume: bool,
    ) -> Result<Submission, Error> {
        if session.id() != self.session {
            return Err(Error::Target);
        }
        session
            .submission(Input::Synthetic, self.notice(row, restarted, text, resume)?)
            .map_err(|_| Error::Backend)
    }
}
