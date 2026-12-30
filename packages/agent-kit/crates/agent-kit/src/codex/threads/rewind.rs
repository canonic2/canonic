//! Select the first excluded native turn from a bounded newest-first scan.
use super::{
    Action, Call, Failure, Result, Success, Value, id, identity, invalid, json, plan::Next, wire,
};
use std::collections::BTreeSet;

/// Native boundaries are stable across retries. Require exclusive write
/// access throughout the scan, review and mutation.
pub enum Rewind {
    /// Keep this turn and everything older. Refuse a missing anchor.
    After(String),
    /// Remove the oldest matching turn and everything newer. No match
    /// means the requested history is already absent.
    FromKnown(Vec<String>),
}

enum Stop {
    After(String),
    Known(BTreeSet<String>),
    /// Only for the new fork, never for a retry on a live source.
    Count(usize),
}

pub(super) struct Scan {
    stop: Stop,
    boundary: Option<String>,
    seen: BTreeSet<String>,
    cursors: BTreeSet<String>,
    revision: Option<String>,
    bytes: usize,
}

impl Scan {
    pub(super) fn new(choice: Rewind) -> Result<Self> {
        let stop = match choice {
            Rewind::After(turn) => {
                id(&turn)?;
                Stop::After(turn)
            }
            Rewind::FromKnown(turns) => {
                if turns.is_empty() || turns.len() > 12_800 {
                    return Err(invalid());
                }
                let mut known = BTreeSet::new();
                for turn in turns {
                    id(&turn)?;
                    if !known.insert(turn) {
                        return Err(invalid());
                    }
                }
                Stop::Known(known)
            }
        };
        Ok(Self::start(stop))
    }

    pub(super) fn fork(count: usize) -> Result<Self> {
        if !(1..=12_800).contains(&count) {
            return Err(invalid());
        }
        Ok(Self::start(Stop::Count(count)))
    }

    fn start(stop: Stop) -> Self {
        Self {
            stop,
            boundary: None,
            seen: BTreeSet::new(),
            cursors: BTreeSet::new(),
            revision: None,
            bytes: 0,
        }
    }

    pub(super) fn request(&self, thread: &str, cursor: Option<&str>) -> Result<Next> {
        let limit = match self.stop {
            Stop::Count(n) => n.min(100),
            _ => 100,
        };
        let mut params = wire::turns(thread, limit, "summary");
        if let Some(cursor) = cursor {
            params["cursor"] = json!(cursor);
        }
        Call::new(Action::Turns, params).map(Next::Call)
    }

    fn consider(&mut self, turn: &str) -> bool {
        match &mut self.stop {
            Stop::After(anchor) => {
                if anchor == turn {
                    return true;
                }
                self.boundary = Some(turn.to_owned());
                false
            }
            Stop::Known(known) => {
                if known.remove(turn) {
                    self.boundary = Some(turn.to_owned());
                }
                known.is_empty()
            }
            Stop::Count(left) => {
                *left -= 1;
                self.boundary = Some(turn.to_owned());
                *left == 0
            }
        }
    }

    fn resolve(&self, thread: &str) -> Result<Next> {
        let Some(before) = &self.boundary else {
            return Ok(Next::Done(Ok(Success::Unchanged)));
        };
        Call::new(
            Action::Revert,
            json!({"threadId":thread,"beforeTurnId":before}),
        )
        .map(Next::Call)
    }

    pub(super) fn page(&mut self, thread: &str, body: &Value) -> Result<Next> {
        let revision = match &body["itemsRevision"] {
            Value::Null => None,
            Value::String(s) if !s.is_empty() && s.len() <= 8192 => Some(s.as_str()),
            _ => return Err(invalid()),
        };
        if self.cursors.is_empty() {
            self.revision = revision.map(str::to_owned);
        } else if self.revision.as_deref() != revision {
            return Ok(Next::Done(Err(Failure::Changed)));
        }
        self.bytes += serde_json::to_vec(body).map_err(|_| invalid())?.len();
        if self.bytes > 8 * 1024 * 1024 {
            return Err(invalid());
        }
        let rows = body["data"].as_array().ok_or_else(invalid)?;
        let cursor = body["nextCursor"].as_str();
        if let Some(s) = cursor
            && (s.is_empty()
                || s.len() > 8192
                || self.cursors.len() >= 127
                || !self.cursors.insert(s.into()))
        {
            return Err(invalid());
        }
        for row in rows {
            if !self.seen.insert(identity(&row["id"])?.to_owned()) {
                return Ok(Next::Done(Err(Failure::Changed)));
            }
            if !matches!(
                row["status"].as_str(),
                Some("completed" | "failed" | "interrupted")
            ) {
                return Ok(Next::Done(Err(Failure::Busy)));
            }
        }
        for row in rows {
            if self.consider(identity(&row["id"])?) {
                return self.resolve(thread);
            }
        }
        if cursor.is_some() {
            self.request(thread, cursor)
        } else if matches!(self.stop, Stop::Known(_)) {
            self.resolve(thread)
        } else {
            Ok(Next::Done(Err(Failure::MissingBoundary)))
        }
    }
}
