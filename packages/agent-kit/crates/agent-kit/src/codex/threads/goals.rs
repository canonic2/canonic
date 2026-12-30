//! Native thread goals on a host-authorized Codex connection. These calls
//! change persisted goal metadata only. Supply any turn input separately.
use super::{Action, Call, id, identity, invalid};
use crate::relay::Result;
use serde_json::{Value, json};

mod run;
pub use run::{Decision, Run};

/// Omit the field to retain the budget. Null explicitly removes it.
#[derive(Default, Clone, Copy)]
pub enum Budget {
    #[default]
    Keep,
    Remove,
    Tokens(u64),
}

/// Optional fields for one update. No status, budget or origin is implied.
/// Use the raw call for additional native fields.
#[derive(Default, Clone, Copy)]
pub struct Update<'a> {
    pub objective: Option<&'a str>,
    pub status: Option<&'a str>,
    pub budget: Budget,
    pub origin: Option<&'a str>,
}

fn objective(text: &str) -> Result<&str> {
    if text.trim().is_empty() || text.chars().count() > 4000 {
        return Err(invalid());
    }
    Ok(text)
}

fn tokens(value: &Value) -> Result<u64> {
    value
        .as_u64()
        .filter(|n| *n > 0 && i64::try_from(*n).is_ok())
        .ok_or_else(invalid)
}

pub(super) fn check(action: Action, params: &Value) -> Result<()> {
    if !params["origin"].is_null()
        && !matches!(params["origin"].as_str(), Some("user" | "automatic"))
    {
        return Err(invalid());
    }
    if action != Action::GoalSet {
        if params.as_object().is_none_or(|p| {
            p.keys()
                .any(|key| key != "threadId" && (action != Action::GoalClear || key != "origin"))
        }) {
            return Err(invalid());
        }
        return Ok(());
    }
    if !params["objective"].is_null() {
        objective(params["objective"].as_str().ok_or_else(invalid)?)?;
    }
    if !params["status"].is_null()
        && !matches!(
            params["status"].as_str(),
            Some("active" | "paused" | "complete" | "blocked" | "usageLimited" | "budgetLimited")
        )
    {
        return Err(invalid());
    }
    if !params["tokenBudget"].is_null() {
        tokens(&params["tokenBudget"])?;
    }
    if params["objective"].is_null()
        && params["status"].is_null()
        && params.get("tokenBudget").is_none()
    {
        return Err(invalid());
    }
    Ok(())
}

impl Call {
    /// # Errors
    /// Rejects an empty or invalid native thread ID.
    pub fn read_goal(thread: &str) -> Result<Self> {
        Self::new(Action::GoalGet, json!({"threadId":thread}))
    }

    /// # Errors
    /// Rejects invalid fields and objectives over 4,000 Unicode characters.
    pub fn set_goal(thread: &str, edit: Update<'_>) -> Result<Self> {
        let mut params = json!({"threadId":thread});
        if let Some(text) = edit.objective {
            params["objective"] = json!(text);
        }
        if let Some(status) = edit.status {
            params["status"] = json!(status);
        }
        if let Some(origin) = edit.origin {
            params["origin"] = json!(origin);
        }
        match edit.budget {
            Budget::Keep => {}
            Budget::Remove => params["tokenBudget"] = Value::Null,
            Budget::Tokens(count) => params["tokenBudget"] = json!(count),
        }
        Self::new(Action::GoalSet, params)
    }

    /// # Errors
    /// Rejects an invalid native thread ID or origin.
    pub fn clear_goal(thread: &str, origin: Option<&str>) -> Result<Self> {
        let mut params = json!({"threadId":thread});
        if let Some(origin) = origin {
            params["origin"] = json!(origin);
        }
        Self::new(Action::GoalClear, params)
    }
}

/// Private goal state. Use the raw value for native timestamps and extensions.
#[derive(Clone, Copy)]
pub struct Goal<'a> {
    pub thread: &'a str,
    pub objective: &'a str,
    pub status: &'a str,
    pub budget: Option<u64>,
    pub tokens: u64,
    pub seconds: u64,
    pub raw: &'a Value,
}

impl<'a> Goal<'a> {
    /// # Errors
    /// Rejects cross-thread goals, invalid counters and incomplete records.
    pub fn read(thread: &str, raw: &'a Value) -> Result<Self> {
        let owner = identity(&raw["threadId"])?;
        if owner != thread {
            return Err(invalid());
        }
        Ok(Self {
            thread: owner,
            objective: objective(raw["objective"].as_str().ok_or_else(invalid)?)?,
            status: identity(&raw["status"])?,
            budget: raw
                .get("tokenBudget")
                .filter(|n| !n.is_null())
                .map(tokens)
                .transpose()?,
            tokens: raw["tokensUsed"].as_u64().ok_or_else(invalid)?,
            seconds: raw["timeUsedSeconds"].as_u64().ok_or_else(invalid)?,
            raw,
        })
    }
}

/// A missing goal requires an explicit null read or a confirmed clear.
pub enum Receipt<'a> {
    Current(Option<Goal<'a>>),
    Cleared(bool),
}

impl<'a> Receipt<'a> {
    /// Parse a successful native response with its original reviewed call.
    ///
    /// # Errors
    /// Rejects other operations, mismatched targets and malformed receipts.
    pub fn read(call: &Call, body: &'a Value) -> Result<Self> {
        match call.action() {
            Action::GoalGet if body.get("goal") == Some(&Value::Null) => Ok(Self::Current(None)),
            Action::GoalGet | Action::GoalSet => Ok(Self::Current(Some(Goal::read(
                call.thread().ok_or_else(invalid)?,
                &body["goal"],
            )?))),
            Action::GoalClear => Ok(Self::Cleared(
                body["cleared"].as_bool().ok_or_else(invalid)?,
            )),
            _ => Err(invalid()),
        }
    }
}

/// An update may precede a pending reply. Never overwrite a newer
/// notification with a prior read. A cleared goal has no turn or state.
pub struct Notice<'a> {
    pub thread: &'a str,
    pub turn: Option<&'a str>,
    pub goal: Option<Goal<'a>>,
}

impl<'a> Notice<'a> {
    /// Inspect an original server notification, including one delivered
    /// as an unrelated event by the account client.
    ///
    /// # Errors
    /// Rejects malformed goal notices, including cross-thread data.
    pub fn parse(frame: &'a Value) -> Result<Option<Self>> {
        let updated = match frame["method"].as_str() {
            Some("thread/goal/updated") => true,
            Some("thread/goal/cleared") => false,
            _ => return Ok(None),
        };
        if frame.get("id").is_some() {
            return Err(invalid());
        }
        let params = &frame["params"];
        let thread = identity(&params["threadId"])?;
        let turn = match &params["turnId"] {
            Value::Null => None,
            Value::String(s) if updated => Some(id(s)?),
            _ => return Err(invalid()),
        };
        let goal = if updated {
            Some(Goal::read(thread, &params["goal"])?)
        } else if params["goal"].is_null() {
            None
        } else {
            return Err(invalid());
        };
        Ok(Some(Self { thread, turn, goal }))
    }
}
