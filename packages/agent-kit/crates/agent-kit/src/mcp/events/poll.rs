//! One host-reviewed poll, with atomic validation before cursor handoff.
use super::{Client, Connection, Notice, Record, Request, Result, Wire, feed, invalid};
use std::{sync::Arc, time::Duration};

/// Keep this batch private. Reconcile a gap before processing results.
/// Commit the cursor only after all associated work has been accepted.
pub struct Batch {
    pub records: Vec<Record>,
    pub cursor: Option<String>,
    pub truncated: bool,
    pub has_more: bool,
    pub next_poll: Duration,
}

impl<W: Wire> Client<Connection<W>> {
    /// Poll a negotiated, advertised event type once. A missing cursor
    /// starts at the current position. Supply an explicit positive page
    /// limit. If more records are available, poll again with the new cursor
    /// after accepting this batch. Never retry automatically.
    ///
    /// # Errors
    /// Refuses missing capabilities, denied or stale definitions, excessive
    /// output, non-advancing pagination or an invalid event in any position.
    pub fn event_poll(
        &mut self,
        request: Request<'_>,
        max_events: u32,
        approve: impl FnOnce(&serde_json::Value, Request<'_>) -> bool,
    ) -> Result<Batch> {
        if max_events == 0 {
            return Err(invalid());
        }
        let (mut params, payload) = self.review_event(request, "poll", approve)?;
        params["maxEvents"] = max_events.into();
        let reply = self.request("events/poll", params)?;
        Batch::decode(request, max_events, &payload, reply, false)
    }
}

impl Batch {
    pub(super) fn decode(
        request: Request<'_>,
        max_events: u32,
        payload: &super::PreparedSchema,
        mut reply: serde_json::Value,
        streaming: bool,
    ) -> Result<Self> {
        let cursor = feed::cursor(&reply).map_err(|_| invalid())?;
        let truncated = reply["truncated"].as_bool().ok_or_else(invalid)?;
        let has_more = reply["hasMore"].as_bool().ok_or_else(invalid)?;
        let delay = reply["nextPollMs"]
            .as_u64()
            .filter(|n| *n <= 9_007_199_254_740_991)
            .ok_or_else(invalid)?;
        let events = reply["events"].as_array_mut().ok_or_else(invalid)?;
        // A streaming peer can include deliveries on activation or after
        // a gap, and uses a scheduling floor on an empty stalled page.
        if events.len() > max_events as usize
            || !streaming
                && ((request.cursor.is_none() || truncated) && !events.is_empty()
                    || has_more && (cursor.is_none() || (events.is_empty() && !truncated))
                    || (has_more || !events.is_empty()) && cursor.as_deref() == request.cursor)
        {
            return Err(invalid());
        }
        let arguments = Arc::new(request.arguments.clone());
        let mut records = Vec::with_capacity(events.len());
        for item in events {
            if item.get("cursor").is_some_and(|value| !value.is_null()) {
                return Err(invalid());
            }
            let Notice::Event(record) =
                Record::decode(request.name, &arguments, payload, item.take())
                    .map_err(|_| invalid())?
            else {
                return Err(invalid());
            };
            records.push(record);
        }
        Ok(Self {
            records,
            cursor,
            truncated,
            has_more,
            next_poll: Duration::from_millis(delay),
        })
    }
}
