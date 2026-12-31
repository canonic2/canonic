//! Reconcile native Codex JSON Lines records from one authorized rollout.
//! The host supplies event time and a bounded reporting key (for example a
//! model, turn and month). Neither prompt text nor provider metadata is copied.
use super::Tokens;
use serde::Deserialize;

#[derive(Clone, Copy, Debug, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Window {
    pub used_percent: f64,
    pub window_duration_mins: Option<u64>,
    /// Provider timestamp in Unix seconds.
    pub resets_at: Option<i64>,
}

use serde_json::Value;
use std::collections::BTreeMap;

/// A measured request with its original attribution, even after a later turn
/// supplies the evidence needed to confirm it.
#[derive(Debug)]
pub struct Request<K> {
    pub key: K,
    pub at_ms: i64,
    pub tokens: Tokens,
}

/// An unavailable reading is different from a measured zero.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum Error {
    #[error("Invalid Codex usage counters or response identity")]
    Invalid,
    #[error("Codex usage retention limit reached")]
    Limit,
    #[error("Codex usage change cannot be reconciled")]
    Gap,
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
struct Counts {
    input: u64,
    read: u64,
    write: u64,
    output: u64,
    reasoning: u64,
    total: u64,
}

impl Counts {
    fn parse(value: &Value) -> Option<Self> {
        let count = |name: &str, default| value.get(name).map_or(Some(default), Value::as_u64);
        let input = value["input_tokens"].as_u64()?;
        let output = value["output_tokens"].as_u64()?;
        Self {
            input,
            read: count("cached_input_tokens", 0)?,
            write: count("cache_write_input_tokens", 0)?,
            output,
            reasoning: count("reasoning_output_tokens", 0)?,
            total: count("total_tokens", input.checked_add(output)?)?,
        }
        .checked()
    }

    fn checked(self) -> Option<Self> {
        (self.read.checked_add(self.write)? <= self.input
            && self.reasoning <= self.output
            && self.input.checked_add(self.output)? <= self.total)
            .then_some(self)
    }

    fn combine(self, rhs: Self, op: fn(u64, u64) -> Option<u64>) -> Option<Self> {
        Self {
            input: op(self.input, rhs.input)?,
            read: op(self.read, rhs.read)?,
            write: op(self.write, rhs.write)?,
            output: op(self.output, rhs.output)?,
            reasoning: op(self.reasoning, rhs.reasoning)?,
            total: op(self.total, rhs.total)?,
        }
        .checked()
    }

    fn empty(self) -> bool {
        self.input == 0 && self.output == 0
    }

    fn request<K>(self, key: K, at_ms: i64) -> Request<K> {
        Request {
            key,
            at_ms,
            tokens: Tokens {
                input: Some(self.input),
                output: Some(self.output),
                cache_read_input: Some(self.read),
                cache_write_input: Some(self.write),
                reasoning_output: Some(self.reasoning),
            },
        }
    }
}

struct Held<K> {
    key: K,
    at_ms: i64,
    counts: Counts,
}

/// One ledger per session. Never share the response ID space between
/// accounts or import inherited rows as fresh requests. Keep the ledger
/// between turns, including across interruptions.
pub struct Ledger<K> {
    capacity: usize,
    omitted: usize,
    seen: BTreeMap<String, Counts>,
    pending: Vec<Held<K>>,
    baseline: Option<(i64, Counts)>,
    first: Option<(i64, Counts)>,
    last: Option<Counts>,
    identified: bool,
}

impl<K> Ledger<K> {
    /// Bound the combined number of stored response IDs and anonymous
    /// requests. No entry is evicted to admit another.
    #[must_use]
    pub fn new(capacity: usize) -> Self {
        Self {
            capacity,
            omitted: 0,
            seen: BTreeMap::new(),
            pending: Vec::new(),
            baseline: None,
            first: None,
            last: None,
            identified: false,
        }
    }

    /// At end of input these requests still have no confirming snapshot.
    #[must_use]
    pub fn pending(&self) -> usize {
        self.pending.len()
    }

    /// Anonymous requests discarded across incompatible baselines or a
    /// context reset. Include this loss when assessing report coverage.
    #[must_use]
    pub fn omitted(&self) -> usize {
        self.omitted
    }

    /// Feed native rows in file order, including turn contexts. Use the
    /// source timestamp in milliseconds, independent of delivery time.
    /// Return newly confirmed usage only. Empty info and unchanged totals
    /// leave pending work intact.
    ///
    /// # Errors
    /// Limit and invalid inputs make no change. A gap publishes no
    /// requests and establishes the newer valid total as a baseline.
    /// Any error, pending request or omission makes the report incomplete.
    pub fn observe(&mut self, row: &Value, at_ms: i64, key: K) -> Result<Vec<Request<K>>, Error> {
        let payload = &row["payload"];
        match row["type"].as_str() {
            Some("turn_context") => self.identified = false,
            Some("token_usage_record") => return self.record(payload, at_ms, key),
            Some("event_msg") if payload["type"] == "token_count" => {
                return self.snapshot(&payload["info"], at_ms, key);
            }
            _ => {}
        }
        Ok(Vec::new())
    }

    fn record(&mut self, payload: &Value, at_ms: i64, key: K) -> Result<Vec<Request<K>>, Error> {
        let counts = Counts::parse(&payload["usage"]).ok_or(Error::Invalid)?;
        if counts.empty() || counts.input + counts.output != counts.total {
            return Err(Error::Invalid);
        }
        let id = match &payload["response_id"] {
            Value::Null => None,
            Value::String(id) if id.is_empty() => None,
            Value::String(id) if id.len() <= 1024 && !id.trim().is_empty() => Some(id),
            _ => return Err(Error::Invalid),
        };
        if let Some(previous) = id.and_then(|name| self.seen.get(name)) {
            if *previous != counts {
                return Err(Error::Invalid);
            }
            return Ok(Vec::new());
        }
        let Some(id) = id else {
            if self.pending.len().saturating_add(self.seen.len()) >= self.capacity {
                return Err(Error::Limit);
            }
            self.identified = false;
            self.pending.push(Held { key, at_ms, counts });
            return Ok(Vec::new());
        };
        if self.seen.len() >= self.capacity {
            return Err(Error::Limit);
        }
        let total = self
            .baseline
            .map_or_else(Counts::default, |(_, value)| value);
        let advanced = self
            .pending
            .iter()
            .try_fold(total, |sum, entry| {
                sum.combine(entry.counts, u64::checked_add)
            })
            .and_then(|sum| sum.combine(counts, u64::checked_add))
            .ok_or(Error::Invalid)?;
        self.seen.insert(id.clone(), counts);
        self.identified = true;
        self.baseline = Some((at_ms, advanced));
        self.last = Some(counts);
        let mut batch = self.drain();
        batch.push(counts.request(key, at_ms));
        Ok(batch)
    }

    fn drain(&mut self) -> Vec<Request<K>> {
        self.pending
            .drain(..)
            .map(|entry| entry.counts.request(entry.key, entry.at_ms))
            .collect()
    }

    fn snapshot(&mut self, info: &Value, at_ms: i64, key: K) -> Result<Vec<Request<K>>, Error> {
        if !info.is_object() && !info.is_null() {
            return Err(Error::Invalid);
        }
        let raw = &info["last_token_usage"];
        let cumulative = &info["total_token_usage"];
        if info.is_null() || (raw.is_null() && cumulative.is_null()) {
            return Ok(Vec::new());
        }
        let total = if cumulative.is_null() {
            None
        } else {
            Some(Counts::parse(cumulative).ok_or(Error::Invalid)?)
        };
        let previous = self.baseline.map(|(_, value)| value);
        if total.is_some() && total == previous {
            return Ok(Vec::new());
        }
        if self.baseline.is_some_and(|(time, _)| time > at_ms) {
            return Ok(Vec::new());
        }
        if self.identified {
            if let Some(value) = total {
                self.baseline = Some((at_ms, value));
            }
            return Ok(Vec::new());
        }
        let last = Counts::parse(raw).ok_or(Error::Invalid)?;
        if last.empty() {
            self.last = None;
            if let Some(value) = total {
                self.rebase(at_ms, value);
            }
            return Ok(Vec::new());
        }
        if last.total != last.input + last.output {
            return Err(Error::Invalid);
        }
        let Some(total) = total else {
            if self.last == Some(last) {
                return Ok(Vec::new());
            }
            let advanced = previous
                .unwrap_or_default()
                .combine(last, u64::checked_add)
                .ok_or(Error::Invalid)?;
            self.baseline = Some((at_ms, advanced));
            self.last = Some(last);
            return Ok(vec![self.report_last(last, at_ms, key)]);
        };
        if self.first == Some((at_ms, total)) && total == last {
            return Ok(Vec::new());
        }
        let delta = total.combine(previous.unwrap_or_default(), u64::checked_sub);
        let batch = if self.explains(delta, last) {
            self.drain()
        } else if delta == Some(last) || total == last || self.inherited(total, last, at_ms) {
            vec![self.report_last(last, at_ms, key)]
        } else {
            self.rebase(at_ms, total);
            return Err(Error::Gap);
        };
        if total == last {
            self.first = Some((at_ms, total));
        }
        self.last = Some(last);
        self.rebase(at_ms, total);
        Ok(batch)
    }

    fn report_last(&mut self, last: Counts, at_ms: i64, key: K) -> Request<K> {
        if self.pending.last().is_some_and(|held| held.counts == last)
            && let Some(held) = self.pending.pop()
        {
            return last.request(held.key, held.at_ms);
        }
        last.request(key, at_ms)
    }

    fn rebase(&mut self, at_ms: i64, total: Counts) {
        self.baseline = Some((at_ms, total));
        if total.empty() {
            self.first = None;
        }
        self.omitted = self.omitted.saturating_add(self.pending.len());
        self.pending.clear();
    }

    fn inherited(&self, total: Counts, last: Counts, at_ms: i64) -> bool {
        let rewind = self.baseline.is_none_or(|(time, value)| {
            time < at_ms
                && (total.input < value.input
                    || total.output < value.output
                    || total.read < value.read
                    || total.write < value.write
                    || total.reasoning < value.reasoning
                    || total.total < value.total)
        });
        rewind && total.combine(last, u64::checked_sub).is_some()
    }

    fn explains(&self, delta: Option<Counts>, last: Counts) -> bool {
        let Some(change) = delta else {
            return false;
        };
        self.pending
            .last()
            .is_some_and(|held| held.counts.combine(last, u64::checked_sub).is_some())
            && self
                .pending
                .iter()
                .try_fold(Counts::default(), |sum, entry| {
                    sum.combine(entry.counts, u64::checked_add)
                })
                == Some(change)
    }
}
