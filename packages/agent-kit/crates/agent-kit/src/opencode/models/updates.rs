//! Optional tool history for primary requests. Scope a timeline to one
//! session, account and disclosure policy. This stores definitions only.
//! The current authorized tool registry alone may execute a call.
use super::Invalid;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeMap;

mod change;
mod plan;
use change::{Change, validate};
pub use plan::{Placement, flatten};

/// Explicit message positions survive a reload. Omit the sequence for
/// transient messages and consecutive tool results.
pub struct Frame<'a> {
    /// Provider and model alias, excluding the variant.
    pub model: &'a str,
    pub messages: &'a [(Option<u64>, Value)],
    pub tools: &'a [Value],
}

/// A private proposal for a provider that accepts tool markers. Never
/// route a tool call based on the baseline or an earlier declaration.
pub struct Projection {
    pub tools: Vec<Value>,
    pub messages: Vec<Value>,
    pub replayed: bool,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct History {
    model: String,
    first: u64,
    baseline: Vec<Value>,
    changes: Vec<Change>,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Record {
    scope: String,
    session: String,
    history: Option<History>,
}

pub struct Timeline {
    record: Record,
    bytes: usize,
}

fn label(text: &str) -> Result<(), Invalid> {
    if text.trim().is_empty() || text.chars().any(char::is_control) {
        return Err(Invalid);
    }
    Ok(())
}

struct Positions {
    first: u64,
    last: u64,
    ends: BTreeMap<u64, usize>,
}

impl Positions {
    fn find(items: &[(Option<u64>, Value)]) -> Result<Option<Self>, Invalid> {
        let mut ends = BTreeMap::new();
        let mut last = None;
        let mut result_end = None;
        for (index, (seq, msg)) in items.iter().enumerate().rev() {
            let role = msg["role"].as_str().ok_or(Invalid)?;
            let end = result_end.unwrap_or(index);
            if let Some(value) = seq {
                if last.is_some_and(|n| n < *value) {
                    return Err(Invalid);
                }
                last = Some(*value);
                ends.entry(*value).or_insert(end);
            }
            result_end = (role == "tool").then_some(end);
        }
        Ok(ends
            .keys()
            .next()
            .copied()
            .zip(ends.keys().next_back().copied())
            .map(|(first, last)| Self { first, last, ends }))
    }
}

impl Frame<'_> {
    fn plain(&self, tools: Vec<Value>) -> Projection {
        Projection {
            tools,
            messages: self.messages.iter().map(|(_, v)| v.clone()).collect(),
            replayed: false,
        }
    }

    fn propose(&self, stored: Option<&History>) -> Result<(Projection, Option<History>), Invalid> {
        label(self.model)?;
        validate(self.tools)?;
        let Some(at) = Positions::find(self.messages)? else {
            return Ok((self.plain(self.tools.to_vec()), None));
        };
        let mut tools = self.tools.to_vec();
        for tool in &mut tools {
            tool.sort_all_objects();
        }
        let reset = || {
            let state = History {
                model: self.model.into(),
                first: at.first,
                baseline: tools.clone(),
                changes: Vec::new(),
            };
            (self.plain(tools.clone()), Some(state))
        };
        let Some(saved) = stored else {
            return Ok(reset());
        };
        let split = saved.changes.partition_point(|c| c.after <= at.last);
        let tail = split < saved.changes.len();
        let active = &saved.changes[..split];
        if saved.model != self.model
            || saved.first != at.first
            || active.iter().any(|c| !at.ends.contains_key(&c.after))
        {
            return if tail && at.first >= saved.first {
                Ok((self.plain(self.tools.to_vec()), None))
            } else {
                Ok(reset())
            };
        }

        let mut changes = active.to_vec();
        if let Some(delta) = Change::between(at.last, &saved.baseline, active, &tools)? {
            if active.last().is_some_and(|c| c.after == at.last) {
                changes.pop();
                if let Some(replacement) =
                    Change::between(at.last, &saved.baseline, &changes, &tools)?
                {
                    changes.push(replacement);
                }
            } else {
                changes.push(delta);
            }
        }
        let mut messages = Vec::new();
        let mut updates = changes.iter().peekable();
        for (i, (_, message)) in self.messages.iter().enumerate() {
            messages.push(message.clone());
            while updates.peek().is_some_and(|c| at.ends[&c.after] == i) {
                let change = updates.next().ok_or(Invalid)?;
                messages.push(json!({"role":"system","content":[],"tools":{"add":change.add,"remove":change.remove}}));
            }
        }
        let next = (!tail && saved.changes != changes).then(|| History {
            model: saved.model.clone(),
            first: saved.first,
            baseline: saved.baseline.clone(),
            changes,
        });
        Ok((
            Projection {
                tools: saved.baseline.clone(),
                messages,
                replayed: true,
            },
            next,
        ))
    }
}

impl Timeline {
    /// Create an empty timeline with a bound on the private encoded record.
    ///
    /// # Errors
    /// Rejects empty labels and insufficient storage.
    pub fn new(scope: &str, session: &str, bytes: usize) -> Result<Self, Invalid> {
        label(scope)?;
        label(session)?;
        let timeline = Self {
            record: Record {
                scope: scope.into(),
                session: session.into(),
                history: None,
            },
            bytes,
        };
        timeline.save()?;
        Ok(timeline)
    }

    /// Use only host-authenticated private storage. Sequence numbers must
    /// refer to the same transcript as the stored declarations.
    ///
    /// # Errors
    /// Refuses oversized records, invalid changes and scope mismatches.
    pub fn restore(scope: &str, session: &str, bytes: usize, data: &[u8]) -> Result<Self, Invalid> {
        if data.len() > bytes {
            return Err(Invalid);
        }
        let record: Record = serde_json::from_slice(data).map_err(|_| Invalid)?;
        if record.scope != scope || record.session != session {
            return Err(Invalid);
        }
        let mut timeline = Self::new(scope, session, bytes)?;
        if let Some(history) = &record.history {
            label(&history.model)?;
            change::validate_history(history.first, &history.baseline, &history.changes)?;
        }
        timeline.record = record;
        timeline.save()?;
        Ok(timeline)
    }

    /// # Errors
    /// Refuses records exceeding the host's storage budget.
    pub fn save(&self) -> Result<Vec<u8>, Invalid> {
        let data = serde_json::to_vec(&self.record).map_err(|_| Invalid)?;
        if data.len() > self.bytes {
            return Err(Invalid);
        }
        Ok(data)
    }

    /// Review the entire outbound request, including previously declared
    /// tools, before advancing. A shortened view never overwrites the tail.
    ///
    /// # Errors
    /// Invalid input, denial and budget failures leave state unchanged.
    pub fn apply(
        &mut self,
        frame: &Frame<'_>,
        approve: impl FnOnce(&Projection) -> bool,
    ) -> Result<Projection, Invalid> {
        let (output, next) = frame.propose(self.record.history.as_ref())?;
        if !approve(&output) {
            return Err(Invalid);
        }
        if let Some(next) = next {
            let old = self.record.history.replace(next);
            if let Err(e) = self.save() {
                self.record.history = old;
                return Err(e);
            }
        }
        Ok(output)
    }

    /// Clear on compaction, account changes or policy changes. Use a
    /// fresh timeline when changing scope.
    pub fn clear(&mut self) {
        self.record.history = None;
    }

    /// Invalidate on a committed provider or model switch. Use the
    /// provider/model key without the variant, as for [`Frame`].
    pub fn clear_if_model_changed(&mut self, model: &str) {
        if self
            .record
            .history
            .as_ref()
            .is_some_and(|state| state.model != model)
        {
            self.clear();
        }
    }

    /// Drop markers at and after a committed revert boundary.
    pub fn rewind(&mut self, boundary: u64) {
        if let Some(current) = &mut self.record.history {
            if boundary <= current.first {
                self.clear();
            } else {
                current.changes.retain(|c| c.after < boundary);
            }
        }
    }

    /// Copy through the last included sequence in the same private scope.
    ///
    /// # Errors
    /// Requires a different, nonempty session ID and enough storage.
    pub fn fork(&self, session: &str, through: u64) -> Result<Self, Invalid> {
        label(session)?;
        if self.record.session == session {
            return Err(Invalid);
        }
        let mut next = Self {
            bytes: self.bytes,
            record: self.record.clone(),
        };
        session.clone_into(&mut next.record.session);
        if let Some(boundary) = through.checked_add(1) {
            next.rewind(boundary);
        }
        next.save()?;
        Ok(next)
    }
}
