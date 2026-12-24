//! Poll-only delivery with host-owned scheduling and cursor commits.
use super::{Batch, Client, Connection, Record, Request, Result, Value, Wire, invalid};
use std::time::Duration;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Delivery {
    Push,
    Poll,
}

impl Delivery {
    /// Prefer push independently of the order in the advertised catalog.
    /// The host may still choose a different supported delivery.
    #[must_use]
    pub fn opencode(definition: &Value) -> Option<Self> {
        let modes = definition["delivery"].as_array()?;
        if modes.iter().any(|item| item == "push") {
            Some(Self::Push)
        } else if modes.iter().any(|item| item == "poll") {
            Some(Self::Poll)
        } else {
            None
        }
    }
}

/// One position on one approved server and account. To retry an
/// uncommitted page, keep this position and deduplicate by event ID.
pub struct Polling<'a> {
    name: &'a str,
    arguments: &'a Value,
    cursor: Option<String>,
    initial: bool,
    age: Option<u64>,
    max_events: u32,
    floor: Duration,
}

pub struct Activation<'a> {
    pub cursor: Option<&'a str>,
    pub truncated: bool,
}

/// A fully validated page. Reconcile a truncated activation first.
pub struct Page<'a> {
    start: Option<String>,
    active: bool,
    next: Polling<'a>,
    batch: Batch,
}

impl<'a> Page<'a> {
    #[must_use]
    pub fn activation(&self) -> Option<Activation<'_>> {
        self.active.then(|| Activation {
            cursor: if self.batch.records.is_empty() {
                self.heartbeat()
            } else {
                self.start.as_deref()
            },
            truncated: self.batch.truncated,
        })
    }

    /// Only the final record carries the page's new cursor. Use these
    /// positions, not individual push notification cursors.
    pub fn events(&self) -> impl ExactSizeIterator<Item = (&Record, Option<&str>)> {
        let records = &self.batch.records;
        records.iter().enumerate().map(move |(i, record)| {
            let position = if i + 1 == records.len() {
                self.heartbeat()
            } else {
                self.start.as_deref()
            };
            (record, position)
        })
    }

    #[must_use]
    pub fn heartbeat(&self) -> Option<&str> {
        self.next.cursor.as_deref()
    }

    /// Delay from receipt. The host may impose a longer wait.
    #[must_use]
    pub fn delay(&self) -> Duration {
        let progress = !self.batch.records.is_empty() || self.start != self.next.cursor;
        if self.batch.has_more && progress {
            Duration::ZERO
        } else {
            self.batch.next_poll.max(self.next.floor)
        }
    }

    /// Use only after accepting all records and the heartbeat.
    #[must_use]
    pub fn accept(self) -> Polling<'a> {
        self.next
    }
}

impl<'a> Polling<'a> {
    #[must_use]
    pub fn name(&self) -> &str {
        self.name
    }

    /// Enforce a local page cap without changing the peer's request
    /// shape. Resume with the specified age or a one-hour replay window.
    ///
    /// # Errors
    /// Rejects a zero cap or invalid request parameters.
    pub fn opencode(request: Request<'a>, max_events: u32) -> Result<Self> {
        if max_events == 0 {
            return Err(invalid());
        }
        request.params()?;
        Ok(Self {
            name: request.name,
            arguments: request.arguments,
            cursor: request.cursor.map(str::to_owned),
            initial: true,
            age: request
                .cursor
                .map(|_| request.max_age_ms.unwrap_or(3_600_000)),
            max_events,
            floor: Duration::from_secs(3),
        })
    }

    #[must_use]
    pub fn with_floor(mut self, floor: Duration) -> Self {
        self.floor = floor;
        self
    }

    /// Request one page using the current event catalog. No sleep or
    /// implicit retry. Review header disclosures again on every call.
    ///
    /// # Errors
    /// Rejects missing permissions, stale catalogs, delivery failure,
    /// excess events or any invalid payload without advancing position.
    pub fn read<W: Wire>(
        &self,
        client: &mut Client<Connection<W>>,
        approve: impl FnOnce(&Value, Request<'_>) -> bool,
    ) -> Result<Page<'a>> {
        let request = Request {
            name: self.name,
            arguments: self.arguments,
            cursor: self.cursor.as_deref(),
            max_age_ms: self.age,
        };
        let (mut params, payload) = client.review_event(request, "poll", approve)?;
        if self.cursor.is_none() {
            params["cursor"] = Value::Null;
        }
        let reply = client.request("events/poll", params)?;
        let mut batch = Batch::decode(request, self.max_events, &payload, reply, true)?;
        Ok(Page {
            active: self.initial || batch.truncated,
            start: self.cursor.clone(),
            next: Self {
                cursor: batch.cursor.take(),
                initial: false,
                age: None,
                ..*self
            },
            batch,
        })
    }
}
