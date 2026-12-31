//! Named decisions and host-polled deadlines. A signal accepted before
//! the expiry check wins, even when the host checks late.
use super::{Choice, Decision, Kind, Link, Result, Run, Status, Store, Value, conflict, valid};
use serde::{Deserialize, Serialize};

/// A single-choice question. The host selects and authenticates the
/// reviewer. The optional kind is a host-defined grouping label.
#[derive(Serialize, Deserialize, Clone, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Question {
    pub title: String,
    pub choices: Vec<Choice>,
    #[serde(default)]
    pub links: Vec<Link>,
    pub kind: Option<String>,
    /// Measured from entry into this step, in host clock milliseconds.
    pub timeout_ms: Option<u64>,
}

impl Question {
    fn valid(&self) -> bool {
        !self.title.trim().is_empty()
            && self.kind.as_deref().is_none_or(valid)
            && Choice::valid_list(&self.choices)
            && self.links.iter().all(|l| {
                valid(&l.label) && !l.url.trim().is_empty() && !l.url.contains(char::is_control)
            })
    }

    pub(super) fn answer(&self, choice: String, reason: Option<String>) -> Result<Value> {
        if !Choice::accepts(&self.choices, &choice, reason.as_deref()) {
            return Err(conflict());
        }
        let mut answer = serde_json::Map::new();
        answer.insert("choice".into(), Value::String(choice));
        if let Some(reason) = reason {
            answer.insert("reason".into(), Value::String(reason));
        }
        Ok(Value::Object(answer))
    }
}

impl Kind {
    pub(super) fn valid(&self) -> bool {
        !matches!(self, Self::Question(q) if !q.valid())
    }

    pub(super) fn timeout(&self) -> Option<u64> {
        match self {
            Self::Question(q) => q.timeout_ms,
            Self::TimedSignal(ms) => Some(*ms),
            #[cfg(feature = "workflow-sqlite")]
            Self::TimedInbox(ms) => Some(*ms),
            _ => None,
        }
    }

    pub(super) fn waits(&self) -> bool {
        matches!(self, Self::Approval | Self::Question(_) | Self::Signal)
            || self.timeout().is_some()
    }
}

impl Run {
    /// A timeout leaves no decision. A withdrawal records its actor and reason.
    #[must_use]
    pub fn decision(&self, name: &str) -> Option<&Decision> {
        self.decisions.get(name)
    }

    pub(super) fn valid_decisions(&self) -> bool {
        let mut recorded = 0;
        for (step, output) in self.definition.steps.iter().zip(&self.outputs) {
            let Kind::Question(ask) = &step.kind else {
                continue;
            };
            let Some(decision) = self.decision(&step.name) else {
                if !output.is_null() || ask.timeout_ms.is_none() {
                    return false;
                }
                continue;
            };
            recorded += 1;
            if !valid(decision.actor()) {
                return false;
            }
            match decision {
                Decision::Withdrawn { .. } if output.is_null() => {}
                Decision::Answered { .. } => {
                    let Some(choice) = output["choice"].as_str() else {
                        return false;
                    };
                    if output.get("reason").is_some_and(|r| !r.is_string())
                        || !Choice::accepts(&ask.choices, choice, output["reason"].as_str())
                    {
                        return false;
                    }
                }
                Decision::Withdrawn { .. } => return false,
            }
        }
        self.decisions.len() == recorded
    }

    /// Earliest time an explicit expiry check can end this wait.
    #[must_use]
    pub fn wait_until_ms(&self) -> Option<u64> {
        self.wait_until_ms
    }

    pub(super) fn valid_deadline(&self) -> bool {
        let duration = if self.status == Status::Waiting {
            self.current().and_then(|s| s.kind.timeout())
        } else {
            None
        };
        match (duration, self.wait_until_ms) {
            (None, None) => true,
            (Some(ms), Some(deadline)) => deadline >= ms,
            _ => false,
        }
    }

    pub(super) fn wait_kind(&self, name: &str) -> Result<&Kind> {
        self.current()
            .filter(|s| self.status == Status::Waiting && s.name == name)
            .map(|s| &s.kind)
            .ok_or_else(conflict)
    }

    pub(super) fn deliver(&mut self, value: Value, now_ms: u64) -> Result<()> {
        let mut output = serde_json::Map::new();
        output.insert("value".into(), value);
        self.advance(Value::Object(output), now_ms)
    }

    pub(super) fn expire(&mut self, now_ms: u64) -> Result<()> {
        if self.wait_until_ms.is_none_or(|deadline| deadline > now_ms) {
            return Err(conflict());
        }
        self.advance(Value::Null, now_ms)
    }
}

impl Store {
    /// End an unanswered question or direct timed signal with JSON null.
    /// The exact receipt decides which of a late reply and a timeout wins.
    /// For a registered inbox, use its own expiry check.
    ///
    /// # Errors
    /// Rejects early checks, other kinds of wait, stale receipts and I/O failures.
    pub fn expire(&self, run: &Run, name: &str, now_ms: u64) -> Result<Run> {
        self.update(run, |r| match r.wait_kind(name)? {
            Kind::Question(_) | Kind::TimedSignal(_) => r.expire(now_ms),
            _ => Err(conflict()),
        })
    }
}
