//! An in-memory replay log for one authorized principal, event definition
//! and argument set. Rotate the log when any of these change.
use super::{PreparedSchema, Result, Value, bounded, feed, invalid, json, schema, valid};
use crate::relay::FRAME_BYTES;
use std::{
    collections::VecDeque,
    sync::Arc,
    time::{Duration, Instant},
};

mod checkpoint;
pub(super) mod stream;
#[cfg(feature = "mcp-webhooks")]
pub mod webhook;

const MAX_NUMBER: u64 = 9_007_199_254_740_991;
const BODY: usize = FRAME_BYTES - 4096;

fn token() -> Result<String> {
    let mut bytes = [0; 16];
    getrandom::fill(&mut bytes).map_err(|_| invalid())?;
    Ok(format!("{:032x}", u128::from_ne_bytes(bytes)))
}

struct Saved {
    after: String,
    occurred: Instant,
    prior_age: Duration,
    bytes: usize,
    event: Value,
}

impl Saved {
    fn age(&self, now: Instant) -> Duration {
        self.prior_age
            .saturating_add(now.duration_since(self.occurred))
    }
}

struct Start<'a> {
    position: usize,
    cursor: &'a str,
    gap: bool,
}

fn number(params: &Value, key: &str) -> Result<Option<u64>> {
    params
        .get(key)
        .map(|raw| {
            raw.as_u64()
                .filter(|n| *n <= MAX_NUMBER)
                .ok_or_else(invalid)
        })
        .transpose()
}

/// The host owns routing, authorization, clocks and transport.
pub struct Replay {
    identity: Arc<()>,
    last_save: Option<(String, Instant, Duration)>,
    definition: Value,
    name: String,
    arguments: Value,
    payload: PreparedSchema,
    poll: bool,
    push: bool,
    #[cfg(feature = "mcp-webhooks")]
    webhook: bool,
    capacity: usize,
    budget: usize,
    bytes: usize,
    floor: String,
    saved: VecDeque<Saved>,
}

impl Replay {
    /// Bind a reviewed advertised definition and arguments to a bounded
    /// buffer. The byte budget counts serialized occurrences.
    ///
    /// # Errors
    /// Rejects invalid definitions, arguments and limits or an unavailable
    /// source of opaque cursor IDs.
    pub fn new(
        definition: &Value,
        arguments: &Value,
        capacity: usize,
        budget: usize,
    ) -> Result<Self> {
        bounded(definition)?;
        bounded(arguments)?;
        if !valid(definition) || !arguments.is_object() || budget == 0 || capacity == 0 {
            return Err(invalid());
        }
        schema(&definition["inputSchema"])?
            .validate(arguments)
            .map_err(|_| invalid())?;
        let delivery = definition["delivery"].as_array().ok_or_else(invalid)?;
        let poll = delivery.iter().any(|item| item == "poll");
        let push = delivery.iter().any(|item| item == "push");
        let webhook =
            cfg!(feature = "mcp-webhooks") && delivery.iter().any(|item| item == "webhook");
        if !poll && !push && !webhook {
            return Err(invalid());
        }
        Ok(Self {
            identity: Arc::new(()),
            last_save: None,
            definition: definition.clone(),
            name: definition["name"].as_str().ok_or_else(invalid)?.to_owned(),
            arguments: arguments.clone(),
            payload: schema(&definition["payloadSchema"])?,
            poll,
            push,
            #[cfg(feature = "mcp-webhooks")]
            webhook,
            capacity,
            budget,
            bytes: 0,
            floor: token()?,
            saved: VecDeque::new(),
        })
    }

    /// Apply T3's 1,000 milestone limit with a host-selected byte budget.
    ///
    /// # Errors
    /// Returns the errors of [`Replay::new`].
    pub fn t3(definition: &Value, arguments: &Value, budget: usize) -> Result<Self> {
        Self::new(definition, arguments, 1000, budget)
    }

    fn prepare(&self, id: &str, timestamp: &str, data: Value) -> Result<(Value, usize)> {
        bounded(&data)?;
        if id.trim().is_empty()
            || id.len() > 1024
            || timestamp.len() > 128
            || !data.is_object()
            || self.payload.validate(&data).is_err()
        {
            return Err(invalid());
        }
        let mut event = json!({"eventId":id,"name":self.name,"timestamp":timestamp});
        event["data"] = data;
        let bytes = bounded(&event)?;
        if bytes > BODY || bytes > self.budget || !feed::timestamp(&event["timestamp"]) {
            return Err(invalid());
        }
        Ok((event, bytes))
    }

    /// Append in chronological order. Supply the same occurrence time
    /// as an ISO timestamp and an instant on the host's monotonic clock.
    /// Returns false for a duplicate still in the buffer.
    ///
    /// # Errors
    /// Rejects malformed, conflicting, oversized or out-of-order input
    /// without changing the existing replay range.
    pub fn append(
        &mut self,
        id: &str,
        timestamp: &str,
        occurred: Instant,
        data: Value,
    ) -> Result<bool> {
        let (event, bytes) = self.prepare(id, timestamp, data)?;
        if let Some(saved) = self.saved.iter().find(|item| item.event["eventId"] == id) {
            return if saved.event == event {
                Ok(false)
            } else {
                Err(invalid())
            };
        }
        if self
            .saved
            .back()
            .is_some_and(|last| occurred < last.occurred)
        {
            return Err(invalid());
        }
        let after = token()?;
        while self.saved.len() >= self.capacity || self.bytes > self.budget - bytes {
            let Some(first) = self.saved.pop_front() else {
                return Err(invalid());
            };
            self.bytes -= first.bytes;
            self.floor = first.after;
        }
        self.bytes += bytes;
        self.saved.push_back(Saved {
            after,
            occurred,
            prior_age: Duration::ZERO,
            bytes,
            event,
        });
        Ok(true)
    }

    fn head(&self) -> &str {
        self.saved.back().map_or(&self.floor, |v| &v.after)
    }

    fn locate(&self, token: &str) -> Option<usize> {
        if token == self.floor {
            return Some(0);
        }
        self.saved
            .iter()
            .position(|v| v.after == token)
            .map(|i| i + 1)
    }

    fn start(&self, params: &Value, now: Instant) -> Result<Start<'_>> {
        bounded(params)?;
        if params["name"] != self.name
            || params.get("arguments").unwrap_or(&json!({})) != &self.arguments
            || self.saved.back().is_some_and(|last| now < last.occurred)
        {
            return Err(invalid());
        }
        let age = number(params, "maxAgeMs")?.map(Duration::from_millis);
        let Some(cursor) = feed::cursor(params).map_err(|_| invalid())? else {
            return Ok(Start {
                position: self.saved.len(),
                cursor: self.head(),
                gap: false,
            });
        };
        let position = self.locate(&cursor);
        let floor = age.map_or(0, |limit| {
            self.saved.partition_point(|item| item.age(now) > limit)
        });
        let index = position.unwrap_or(0).max(floor);
        let cursor = index
            .checked_sub(1)
            .map_or(self.floor.as_str(), |n| self.saved[n].after.as_str());
        Ok(Start {
            position: index,
            cursor,
            gap: position != Some(index),
        })
    }

    /// Serve one `events/poll` after the host checks this principal and
    /// method. A missing cursor starts now. After eviction or an age gap
    /// return a fresh position first, without crossing the gap in that page.
    ///
    /// # Errors
    /// Refuses unadvertised polling, mismatched arguments and invalid bounds.
    pub fn poll(
        &self,
        params: &Value,
        now: Instant,
        page: u32,
        next_poll_ms: u64,
    ) -> Result<Value> {
        if !self.poll || page == 0 || next_poll_ms > MAX_NUMBER {
            return Err(invalid());
        }
        let start = self.start(params, now)?;
        let limit = number(params, "maxEvents")?
            .unwrap_or(u64::from(page))
            .min(u64::from(page));
        if limit == 0 {
            return Err(invalid());
        }
        let mut cursor = start.cursor;
        let mut events = Vec::new();
        if !start.gap {
            let mut remaining = BODY;
            for saved in self
                .saved
                .iter()
                .skip(start.position)
                .take(usize::try_from(limit).map_err(|_| invalid())?)
            {
                if saved.bytes > remaining {
                    break;
                }
                remaining = remaining.saturating_sub(saved.bytes + 1);
                cursor = &saved.after;
                events.push(saved.event.clone());
            }
        }
        let more = start.position + events.len() < self.saved.len();
        let mut reply =
            json!({"cursor":cursor,"hasMore":more,"truncated":start.gap,"nextPollMs":next_poll_ms});
        reply["events"] = Value::Array(events);
        Ok(reply)
    }
}
