//! Independent retries advance a single contiguous acknowledgement watermark.
use super::super::token;
use super::{
    Arc, Clock, Duration, Headers, Instant, Lease, Post, Replay, Result, Settings, Subscriptions,
    Value, invalid, json, timestamp,
};

/// Never include endpoint response text in a failure.
#[derive(Clone, Copy)]
pub enum Outcome {
    Http(u16),
    ConnectionRefused,
    Timeout,
    Tls,
}

/// One step. Continue pumping after a retry is scheduled to serve
/// independent events. Wake at the earliest outstanding timer or append.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Report {
    Idle(Option<Instant>),
    Accepted,
    RetryAt(Instant),
    Abandoned,
    Terminated,
    Inactive,
}

struct Message {
    id: String,
    body: Vec<u8>,
    due: Instant,
    deadline: Instant,
    attempts: u32,
}

pub(super) struct Pending {
    after: String,
    gap: bool,
    message: Option<Message>,
}

impl Message {
    fn new(kind: &str, body: &Value, clock: Clock, settings: Settings) -> Result<Self> {
        let deadline = clock
            .now
            .checked_add(Duration::from_millis(settings.retry_window_ms))
            .ok_or_else(invalid)?;
        Ok(Self {
            id: format!("msg_{kind}_{}", token()?),
            body: serde_json::to_vec(body).map_err(|_| invalid())?,
            due: clock.now,
            deadline,
            attempts: 0,
        })
    }

    fn post(
        &self,
        id: &str,
        lease: &Lease,
        clock: Clock,
        send: impl FnOnce(Post<'_>) -> Outcome,
    ) -> Outcome {
        let timestamp = (clock.unix_ms / 1000).to_string();
        let previous = lease
            .previous
            .as_ref()
            .filter(|(until, _)| *until > clock.now)
            .map(|(_, secret)| secret);
        let signature = lease
            .secret
            .signatures(previous, &self.id, &timestamp, &self.body);
        let headers = Headers {
            subscription: id,
            message: &self.id,
            timestamp: &timestamp,
            signature: &signature,
        };
        send(Post {
            url: &lease.url,
            headers,
            body: &self.body,
        })
    }

    fn retry(&mut self, now: Instant, settings: Settings) -> Report {
        self.attempts += 1;
        if self.attempts < settings.attempts {
            let scale = 1_u64.checked_shl(self.attempts - 1).unwrap_or(u64::MAX);
            let delay = Duration::from_millis(settings.initial_delay_ms.saturating_mul(scale));
            if let Some(due) = now.checked_add(delay).filter(|time| *time < self.deadline) {
                self.due = due;
                return Report::RetryAt(due);
            }
        }
        Report::Abandoned
    }
}

impl Lease {
    fn ready(
        &mut self,
        source: &Replay,
        clock: Clock,
        settings: Settings,
    ) -> Result<Option<usize>> {
        if let Some(index) = self.pending.iter().position(|work| {
            work.message
                .as_ref()
                .is_some_and(|msg| msg.due <= clock.now)
        }) {
            return Ok(Some(index));
        }
        if self.pending.len() >= settings.pending
            || self.pending.front().is_some_and(|work| work.gap)
        {
            return Ok(None);
        }
        let last = self
            .pending
            .back()
            .map_or(self.cursor.as_str(), |last| last.after.as_str());
        let (after, gap, message) = if let Some(index) = source.locate(last) {
            let Some(saved) = source.saved.get(index) else {
                return Ok(None);
            };
            let mut body = saved.event.clone();
            body["cursor"] = json!(self.cursor);
            (
                &saved.after,
                false,
                Message::new("event", &body, clock, settings)?,
            )
        } else {
            // Drain every older attempt before announcing a new floor.
            if !self.pending.is_empty() {
                return Ok(None);
            }
            let gap = json!({"type":"gap","cursor":source.floor});
            (
                &source.floor,
                true,
                Message::new("gap", &gap, clock, settings)?,
            )
        };
        let index = self.pending.len();
        self.pending.push_back(Pending {
            after: after.clone(),
            gap,
            message: Some(message),
        });
        Ok(Some(index))
    }

    fn finish(&mut self, index: usize, report: Report) {
        if matches!(report, Report::Accepted | Report::Abandoned) {
            self.pending[index].message = None;
            while let Some(done) = self.pending.pop_front_if(|work| work.message.is_none()) {
                self.cursor = done.after;
            }
        }
    }

    fn attempt(
        &mut self,
        id: &str,
        index: usize,
        clock: Clock,
        settings: Settings,
        send: impl FnOnce(Post<'_>) -> Outcome,
    ) -> Result<Report> {
        let date = timestamp(clock.unix_ms)?;
        let mut msg = self.pending[index].message.take().ok_or_else(invalid)?;
        if clock.now >= msg.deadline {
            return Ok(Report::Abandoned);
        }
        let outcome = msg.post(id, self, clock, send);
        let category = match outcome {
            Outcome::Http(200..=299) => {
                self.failure = None;
                self.delivered = Some(date);
                return Ok(Report::Accepted);
            }
            Outcome::Http(400..=499) => "http_4xx",
            Outcome::Http(_) => "http_5xx",
            Outcome::ConnectionRefused => "connection_refused",
            Outcome::Timeout => "timeout",
            Outcome::Tls => "tls_error",
        };
        self.failure.get_or_insert((category, date)).0 = category;
        if matches!(outcome, Outcome::Http(410 | 413)) {
            return Ok(Report::Abandoned);
        }
        let report = msg.retry(clock.now, settings);
        if matches!(report, Report::RetryAt(_)) {
            self.pending[index].message = Some(msg);
        }
        Ok(report)
    }
}

impl Subscriptions {
    /// Recheck access immediately before each attempt under the host's
    /// dispatch lock. A denial drops the lease and replaces pending data
    /// with one best-effort signed termination. Only pass a routing ID
    /// previously issued to this host. Never accept it as authorization.
    ///
    /// # Errors
    /// Rejects a foreign source, inconsistent clocks or unavailable message IDs.
    pub fn pump(
        &mut self,
        source: &Replay,
        id: &str,
        clock: Clock,
        authorized: bool,
        send: impl FnOnce(Post<'_>) -> Outcome,
    ) -> Result<Report> {
        if !Arc::ptr_eq(&source.identity, &self.identity) {
            return Err(invalid());
        }
        self.expire(clock.now)?;
        if !authorized {
            let Some(lease) = self.leases.remove(id) else {
                return Ok(Report::Inactive);
            };
            let body = json!({"type":"terminated","error":{"code":-32024,"message":"Forbidden"}});
            let message = Message::new("terminated", &body, clock, self.settings)?;
            message.post(id, &lease, clock, send);
            return Ok(Report::Terminated);
        }
        let Some(lease) = self.leases.get_mut(id) else {
            return Ok(Report::Inactive);
        };
        if source
            .saved
            .back()
            .is_some_and(|item| item.occurred > clock.now)
        {
            return Err(invalid());
        }
        let Some(index) = lease.ready(source, clock, self.settings)? else {
            let wake = lease
                .pending
                .iter()
                .filter_map(|work| work.message.as_ref().map(|m| m.due))
                .min();
            return Ok(Report::Idle(wake));
        };
        let report = lease.attempt(id, index, clock, self.settings, send)?;
        lease.finish(index, report);
        Ok(report)
    }
}
