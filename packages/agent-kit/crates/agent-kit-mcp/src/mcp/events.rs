//! Modern MCP events. The caller chooses which service and event
//! to trust, persists cursors and decides how to handle a replay gap.
use super::{
    Catalog, Client, Connection, PreparedSchema, Result, Value, Wire, bounded, invalid, json,
    schema,
};
use std::time::{Duration, Instant};
mod feed;
mod pages;
mod poll;
mod replay;
pub use feed::{Error, Fault, Feed, Notice, Record};
pub use pages::{Activation, Delivery, Page, Polling};
pub use poll::Batch;
pub use replay::Replay;
pub use replay::stream::Stream;
#[cfg(feature = "mcp-webhooks")]
pub use replay::webhook;

pub const EXTENSION: &str = "io.modelcontextprotocol/events";
pub(super) const CHANGED: &str = "notifications/events/list_changed";

#[must_use]
pub fn valid(entry: &Value) -> bool {
    let input = &entry["inputSchema"];
    let payload = &entry["payloadSchema"];
    entry["name"].as_str().is_some_and(|s| !s.trim().is_empty())
        && entry.get("title").is_none_or(Value::is_string)
        && entry.get("description").is_none_or(Value::is_string)
        && entry["delivery"]
            .as_array()
            .is_some_and(|items| !items.is_empty() && items.iter().all(Value::is_string))
        && input.is_object()
        && payload.is_object()
        && super::valid_headers(input)
        && schema(input).is_ok()
        && schema(payload).is_ok()
}

/// All parameters, including a saved cursor, are private to the approved
/// server, account and argument set. Omit a cursor for a fresh stream.
#[derive(Clone, Copy)]
pub struct Request<'a> {
    pub name: &'a str,
    pub arguments: &'a Value,
    pub cursor: Option<&'a str>,
    pub max_age_ms: Option<u64>,
}

impl<'a> Request<'a> {
    #[must_use]
    pub fn new(name: &'a str, arguments: &'a Value) -> Self {
        Self {
            name,
            arguments,
            cursor: None,
            max_age_ms: None,
        }
    }

    /// Request the `OpenCode` client's one-hour replay window unless the
    /// caller already supplied a limit.
    #[must_use]
    pub fn resume(mut self, cursor: &'a str) -> Self {
        self.cursor = Some(cursor);
        self.max_age_ms.get_or_insert(3_600_000);
        self
    }

    fn params(self) -> Result<Value> {
        bounded(self.arguments)?;
        if !self.arguments.is_object() || self.max_age_ms.is_some_and(|n| n > 9_007_199_254_740_991)
        {
            return Err(invalid());
        }
        let mut value = json!({"name":self.name,"arguments":self.arguments});
        if let Some(cursor) = self.cursor {
            value["cursor"] = cursor.into();
        }
        if let Some(age) = self.max_age_ms {
            value["maxAgeMs"] = age.into();
        }
        bounded(&value)?;
        Ok(value)
    }
}

/// Silence limits measured by the host's monotonic clock. The transport
/// must also enforce a finite lifetime and cancel blocked reads.
#[derive(Clone, Copy)]
pub struct Timing {
    pub initial: Duration,
    pub missed: u32,
}

impl Timing {
    #[must_use]
    pub const fn opencode() -> Self {
        Self {
            initial: Duration::from_secs(90),
            missed: 3,
        }
    }
}

impl<W: Wire> Client<Connection<W>> {
    /// Prepare one stream from the current event list. Inspect the
    /// definition, mirrored parameters and replay request before approval.
    /// Send the frame once on this connection. Route replies by feed ID.
    ///
    /// # Errors
    /// Rejects missing capabilities, unknown or non-push events, invalid
    /// inputs, withheld approval, stale definitions and failed connections.
    pub fn event_stream(
        &mut self,
        request: Request<'_>,
        timing: Timing,
        now: Instant,
        approve: impl FnOnce(&Value, Request<'_>) -> bool,
    ) -> Result<(Feed, Value)> {
        if timing.initial.is_zero() || timing.missed == 0 {
            return Err(invalid());
        }
        let (params, payload) = self.review_event(request, "push", approve)?;
        let (sequence, frame) = self.transport.stream_frame("events/stream", params)?;
        let feed = Feed::new(
            sequence,
            request,
            payload,
            timing,
            now,
            self.pending.clone(),
        );
        Ok((feed, frame))
    }

    fn review_event(
        &self,
        request: Request<'_>,
        delivery: &str,
        approve: impl FnOnce(&Value, Request<'_>) -> bool,
    ) -> Result<(Value, PreparedSchema)> {
        if !self.transport.supports_events() {
            return Err(invalid());
        }
        let definition = self.lookup(Catalog::Events, request.name)?;
        if !definition["delivery"]
            .as_array()
            .is_some_and(|items| items.iter().any(|value| value == delivery))
        {
            return Err(invalid());
        }
        let params = request.params()?;
        schema(&definition["inputSchema"])?
            .validate(request.arguments)
            .map_err(|_| invalid())?;
        let payload = schema(&definition["payloadSchema"])?;
        if !approve(definition, request) {
            return Err(super::error("denied", "MCP event request denied"));
        }
        self.lookup(Catalog::Events, request.name)?;
        Ok((params, payload))
    }
}
