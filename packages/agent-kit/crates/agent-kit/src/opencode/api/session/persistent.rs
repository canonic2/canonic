//! Optional Persistent mode support. Reconcile one trusted session after
//! model or agent changes. Hosts own activation, wording and execution limits.
//! A reminder never grants more runtime or access.
use super::{Action, Error, Value, json};
use crate::opencode::models::Resolved;
use serde::{Deserialize, Serialize};

/// Native keys. Reserve them only if the host supplies this plugin's behavior.
pub const KEY: &str = "openai.persistent-mode";
pub const REMINDER: &str = "openai.persistent-reminder";

/// Recognize an advertised Persistent variant under the current account.
/// Resolve the agent's default first if the session has no model override.
#[must_use]
pub fn selected(model: &Resolved<'_>) -> bool {
    model.variant.is_some_and(|variant| {
        variant["id"] == "persistent"
            && (model.provider["id"] == "openai"
                || variant["settings"]["reasoningEffort"] == "disabled")
    })
}

/// Propose a change to the instruction list. Leave an existing entry intact
/// while active, even if its value differs from the proposed text. Only use
/// this if the host owns the reserved key. Do not run a second copy beside
/// the native plugin.
///
/// # Errors
/// Refuses invalid entries, duplicate keys and absent activation text.
pub fn instruction(
    entries: &[Value],
    active: bool,
    text: &str,
) -> Result<Option<Action<'static>>, Error> {
    let mut keys = std::collections::BTreeSet::new();
    for item in entries {
        let key = item["key"]
            .as_str()
            .filter(|key| !key.is_empty())
            .ok_or(Error::Response)?;
        if !keys.insert(key) || item.get("value").is_none() {
            return Err(Error::Response);
        }
    }
    match (active, keys.contains(KEY)) {
        (true, false) if text.trim().is_empty() => Err(Error::Parameters),
        (true, false) => Ok(Some(Action::PutInstruction(KEY, text.into()))),
        (false, true) => Ok(Some(Action::RemoveInstruction(KEY))),
        _ => Ok(None),
    }
}

/// Absolute times in Unix milliseconds for one active turn.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Budget {
    pub deadline: u64,
    pub renewed: u64,
}

/// State on a synthetic message, also valid after disabling the mode.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct State {
    pub clock: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub budget: Option<Budget>,
}

impl State {
    /// Read a trusted synthetic history record. Skip unrelated messages,
    /// including user messages carrying the same metadata.
    #[must_use]
    pub fn read(message: &Value) -> Option<Self> {
        if message["type"] != "synthetic" {
            return None;
        }
        let data = message.get("metadata")?.get(REMINDER)?;
        if data.get("budget").is_some_and(Value::is_null) {
            return None;
        }
        Self::deserialize(data).ok()
    }
}

/// One due notice. The host supplies the text.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Notice {
    Start { deadline: u64 },
    Renew { deadline: u64 },
    Clock { now: u64 },
    Clear,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Plan {
    pub state: State,
    pub notices: Vec<Notice>,
}

impl Plan {
    /// Format step-hook messages in order, without adding any other text.
    /// Preserve their metadata in the journal. Apply developer authority
    /// only to verified host-generated messages when building model input.
    ///
    /// # Errors
    /// Rejects an empty rendering before returning any messages.
    pub fn render(&self, mut format: impl FnMut(Notice) -> String) -> Result<Vec<Value>, Error> {
        self.notices
            .iter()
            .map(|&notice| {
                let text = format(notice);
                if text.trim().is_empty() {
                    return Err(Error::Parameters);
                }
                Ok(json!({"text":text,"metadata":{(REMINDER):self.state}}))
            })
            .collect()
    }
}

/// Timing policy in milliseconds. Only opt into these values for native
/// compatibility. Enforce the application's actual deadline separately.
pub struct Timing {
    pub budget: u64,
    pub renewal: u64,
    pub tick: u64,
}

pub const NATIVE: Timing = Timing {
    budget: 86_400_000,
    renewal: 43_200_000,
    tick: 1_000,
};

/// A snapshot taken just before a model step. Supply the visible context
/// oldest first. `enabled` tracks presence of the instruction at this step.
#[derive(Clone, Copy)]
pub struct Step<'a> {
    pub enabled: bool,
    pub child: bool,
    pub first: bool,
    pub now: u64,
    pub window: &'a [Value],
}

impl Timing {
    /// Read the same session's synthetic message history newest first.
    /// Pass a lazy iterator over pages. Stop on the most recent valid state.
    /// When disabled the native plugin searches only the latest 20 rows.
    /// Record a plan as shown only after its messages have been delivered.
    ///
    /// # Errors
    /// Rejects an unrepresentable deadline and propagates history errors.
    pub fn plan<'a>(
        &self,
        step: Step<'_>,
        history: impl IntoIterator<Item = Result<&'a Value, Error>>,
    ) -> Result<Option<Plan>, Error> {
        let active = step.enabled && !step.child;
        let shown = if active {
            step.window.iter().rev().find_map(State::read)
        } else {
            None
        };
        let mut last = shown;
        if last.is_none() {
            let limit = if active { usize::MAX } else { 20 };
            for row in history.into_iter().take(limit) {
                last = State::read(row?);
                if last.is_some() {
                    break;
                }
            }
        }
        if !active {
            return Ok(last.filter(|s| s.budget.is_some()).map(|s| Plan {
                state: State {
                    clock: s.clock,
                    budget: None,
                },
                notices: vec![Notice::Clear],
            }));
        }
        let idle = step.window.last().and_then(State::read).is_some();
        let previous = if step.first && !idle {
            None
        } else {
            last.and_then(|state| state.budget)
        };
        let now = step.now;
        let renew = previous.is_none_or(|old| now.saturating_sub(old.renewed) >= self.renewal);
        let full = previous.is_none() || shown.is_none_or(|s| s.budget.is_none());
        let tick = full || shown.is_none_or(|s| now.saturating_sub(s.clock) >= self.tick);
        if !renew && !tick {
            return Ok(None);
        }
        let budget = match previous {
            Some(old) if !renew => old,
            _ => Budget {
                deadline: now.checked_add(self.budget).ok_or(Error::Parameters)?,
                renewed: now,
            },
        };
        let deadline = budget.deadline;
        let mut notices = Vec::new();
        if full {
            notices.push(Notice::Start { deadline });
        } else if renew {
            notices.push(Notice::Renew { deadline });
        }
        let clock = if tick {
            notices.push(Notice::Clock { now });
            now
        } else {
            shown.ok_or(Error::Response)?.clock
        };
        Ok(Some(Plan {
            state: State {
                clock,
                budget: Some(budget),
            },
            notices,
        }))
    }
}
