use super::{Error, Strategy, Value};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

/// Exact model, deployment and tenant identity. Use a nonsecret scope ID.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Binding {
    pub provider: String,
    pub model: String,
    pub scope: String,
}

impl Binding {
    pub(in crate::opencode) fn valid(&self) -> bool {
        [&self.provider, &self.model, &self.scope]
            .iter()
            .all(|s| !s.trim().is_empty())
    }
}

/// A complete exchange. Group tool requests with their results. The
/// application supplies shorter text or attachment descriptions separately.
#[derive(Clone, Serialize, Deserialize)]
pub struct Exchange {
    pub id: String,
    pub tokens: u64,
    pub body: Value,
    pub reduced: Option<Value>,
}

#[derive(Clone, Serialize, Deserialize)]
pub enum Replacement {
    Summary(String),
    /// Treat the checkpoint as opaque. Never expose it to a different
    /// provider, model or authority.
    Native(Value),
}

impl Replacement {
    pub(super) fn accepts(&self, strategy: Strategy) -> bool {
        match (self, strategy) {
            (Self::Summary(text), Strategy::Summary) => !text.trim().is_empty(),
            (Self::Native(value), Strategy::Native) => {
                value.as_object().is_some_and(|obj| !obj.is_empty())
            }
            _ => false,
        }
    }
}

#[derive(Serialize, Deserialize)]
pub(super) struct Checkpoint {
    pub route: Binding,
    pub start: usize,
    pub through: usize,
    pub replacement: Replacement,
}

/// Only applied checkpoints are durable. Original exchanges always remain
/// in the archive for model switches, forks and recovery.
#[derive(Default, Serialize, Deserialize)]
pub(super) struct Archive {
    pub scope: String,
    pub exchanges: Vec<Exchange>,
    pub checkpoint: Option<Checkpoint>,
    pub manual: BTreeMap<String, String>,
    pub pending: Option<String>,
    pub recovery: BTreeSet<String>,
    pub overflow: bool,
}

pub struct Context<'a> {
    pub checkpoint: Option<&'a Replacement>,
    /// The actual model inputs, in order, after the checkpoint.
    pub messages: Vec<&'a Value>,
    pub start: usize,
}

impl Archive {
    pub(super) fn visible(&self, route: &Binding) -> Option<&Checkpoint> {
        self.checkpoint.as_ref().filter(|cp| match cp.replacement {
            Replacement::Native(_) => cp.route == *route,
            Replacement::Summary(_) => cp.route.scope == route.scope,
        })
    }

    pub(super) fn context(&self, route: &Binding) -> Context<'_> {
        let checkpoint = self.visible(route);
        let start = checkpoint.map_or(0, |cp| cp.start);
        let reduced = checkpoint
            .filter(|cp| matches!(cp.replacement, Replacement::Summary(_)))
            .map_or(0, |cp| cp.through);
        let messages = self
            .exchanges
            .iter()
            .enumerate()
            .skip(start)
            .map(|(index, row)| {
                if index < reduced {
                    row.reduced.as_ref().unwrap_or(&row.body)
                } else {
                    &row.body
                }
            })
            .collect();
        Context {
            checkpoint: checkpoint.map(|cp| &cp.replacement),
            messages,
            start,
        }
    }

    pub(super) fn validate(&self) -> Result<(), Error> {
        let mut seen = BTreeSet::new();
        if self.scope.trim().is_empty()
            || self.exchanges.iter().any(|e| {
                e.id.trim().is_empty()
                    || e.body.is_null()
                    || e.reduced.as_ref().is_some_and(Value::is_null)
                    || !seen.insert(&e.id)
            })
            || self
                .pending
                .as_ref()
                .is_some_and(|id| self.manual.get(id) != Some(id))
            || self.manual.iter().any(|(id, first)| {
                !id.starts_with("msg_")
                    || !super::super::api::segment(id)
                    || self.manual.get(first) != Some(first)
            })
            || self.recovery.iter().any(|id| id.trim().is_empty())
            || (self.overflow && self.recovery.is_empty())
        {
            return Err(Error::History);
        }
        if let Some(cp) = &self.checkpoint {
            let strategy = match cp.replacement {
                Replacement::Native(_) => Strategy::Native,
                Replacement::Summary(_) => Strategy::Summary,
            };
            if cp.route.scope != self.scope
                || !cp.route.valid()
                || !cp.replacement.accepts(strategy)
                || cp.start == 0
                || cp.start > cp.through
                || cp.through > self.exchanges.len()
            {
                return Err(Error::History);
            }
        }
        Ok(())
    }

    /// Leave at least the oldest complete exchange to be replaced.
    pub(super) fn retain(&self, route: &Binding, keep: u64) -> Result<usize, Error> {
        let start = self.visible(route).map_or(0, |cp| cp.start);
        if self.exchanges.len() <= start {
            return Err(Error::NoRoom);
        }
        let mut left = keep;
        let mut index = self.exchanges.len();
        while index > start + 1 {
            let Some(next) = left.checked_sub(self.exchanges[index - 1].tokens) else {
                break;
            };
            left = next;
            index -= 1;
        }
        Ok(index)
    }
}
