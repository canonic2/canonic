//! Project Claude Code's native goal messages on a private ordered stream.
//! No ordinary prompt or model text can create or clear a goal.
use super::tasks::Task;
use crate::relay::{Result, error};
use serde_json::Value;

fn invalid() -> crate::relay::Error {
    error("claude_goal", "Invalid or conflicting Claude goal evidence")
}

/// Private transcript state. Completion is inferred from a checked root
/// turn. Confirm it separately when the application requires stronger proof.
#[derive(Clone, PartialEq, Eq)]
pub struct Goal {
    pub objective: String,
    pub checks: u64,
    pub feedback: Option<String>,
    pub complete: bool,
}

/// A pending MCP background task alone does not defer Claude's check.
/// Treat unidentified tasks conservatively until the host classifies them.
#[must_use]
pub fn defers_check(task: &Task) -> bool {
    task.task_type.as_deref() != Some("mcp_task")
}

/// Scope each tracker to one native session. Missing transcript events
/// require reconciliation before inferring completion.
pub struct Tracker {
    session: String,
    goal: Option<Goal>,
    checked: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Change {
    Ignored,
    Set,
    Reported,
    Feedback,
    Cleared,
    Completed,
}

impl Tracker {
    /// # Errors
    /// Requires a nonempty, bounded native session ID.
    pub fn new(session: &str) -> Result<Self> {
        if session.trim().is_empty() || session.len() > 512 || session.contains(char::is_control) {
            return Err(invalid());
        }
        Ok(Self {
            session: session.into(),
            goal: None,
            checked: false,
        })
    }

    #[must_use]
    pub fn goal(&self) -> Option<&Goal> {
        self.goal.as_ref()
    }

    /// Discard only the current turn's evidence on a stop or lost result.
    pub fn interrupt(&mut self) {
        self.checked = false;
    }

    fn clear(&mut self) -> Change {
        self.checked = false;
        self.goal = None;
        Change::Cleared
    }

    /// Observe each frame, including the final result. For that result,
    /// include unresolved background work and any pending host checks.
    ///
    /// # Errors
    /// Rejects foreign sessions and invalid counters. Never infer
    /// completion across a stream gap.
    pub fn observe(&mut self, frame: &Value, deferred: bool) -> Result<Change> {
        if frame["session_id"] != self.session {
            return Err(invalid());
        }
        if frame
            .get("parent_tool_use_id")
            .is_some_and(|v| !v.is_null())
        {
            return Ok(Change::Ignored);
        }
        match frame["type"].as_str() {
            Some("result") => {
                let checked = std::mem::take(&mut self.checked);
                if checked
                    && !deferred
                    && frame["subtype"] == "success"
                    && frame["is_error"] == false
                    && (frame["terminal_reason"].is_null()
                        || frame["terminal_reason"] == "completed")
                    && let Some(goal) = &mut self.goal
                    && !goal.complete
                {
                    goal.complete = true;
                    return Ok(Change::Completed);
                }
            }
            Some("system")
                if frame["subtype"] == "notification" && frame["key"] == "stop-hook-block-cap" =>
            {
                self.interrupt();
            }
            Some("system")
                if frame["subtype"] == "informational"
                    && frame["content"].as_str().is_some_and(|s| {
                        s.starts_with("Goal cleared after an unrecoverable error (")
                    }) =>
            {
                return Ok(self.clear());
            }
            Some("assistant") if frame.get("parent_tool_use_id") == Some(&Value::Null) => {
                if let Some(model) = frame["message"]["model"].as_str() {
                    if model == "<synthetic>" {
                        return self.report(content(&frame["message"]["content"]).trim());
                    }
                    self.checked =
                        !model.is_empty() && self.goal.as_ref().is_some_and(|g| !g.complete);
                }
            }
            Some("user")
                if frame.get("parent_tool_use_id") == Some(&Value::Null)
                    && frame["isSynthetic"] == true =>
            {
                if let Some(goal) = &mut self.goal
                    && let Some(feedback) = content(&frame["message"]["content"])
                        .strip_prefix("Stop hook feedback:\n[")
                        .and_then(|s| s.strip_prefix(&goal.objective))
                        .and_then(|s| s.strip_prefix("]: "))
                {
                    goal.checks = goal.checks.checked_add(1).ok_or_else(invalid)?;
                    goal.feedback = Some(feedback.trim().to_owned());
                    goal.complete = false;
                    self.checked = false;
                    return Ok(Change::Feedback);
                }
            }
            _ => {}
        }
        Ok(Change::Ignored)
    }

    fn report(&mut self, text: &str) -> Result<Change> {
        if text.starts_with("Goal cleared: ") || text.starts_with("No goal set") {
            return Ok(self.clear());
        }
        if let Some(objective) = text
            .strip_prefix("Goal set: ")
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            self.checked = false;
            self.goal = Some(Goal {
                objective: objective.into(),
                checks: 0,
                feedback: None,
                complete: false,
            });
            return Ok(Change::Set);
        }
        let Some((name, checks)) = active(text)? else {
            return Ok(Change::Ignored);
        };
        if let Some(goal) = &mut self.goal
            && goal.objective == name
        {
            goal.checks = checks;
            goal.complete = false;
        } else {
            self.checked = false;
            self.goal = Some(Goal {
                objective: name.into(),
                checks,
                feedback: None,
                complete: false,
            });
        }
        Ok(Change::Reported)
    }
}

fn active(text: &str) -> Result<Option<(&str, u64)>> {
    let Some(rest) = text.strip_prefix("Goal active: ") else {
        return Ok(None);
    };
    let mut offset = 0;
    for segment in rest.split_inclusive(')') {
        let start = offset;
        offset += segment.len();
        let Some((before, count)) = segment
            .strip_suffix(')')
            .and_then(|part| part.rsplit_once(" ("))
        else {
            continue;
        };
        let name = rest[..start + before.len()].trim();
        if name.is_empty() {
            continue;
        }
        if count == "not yet evaluated" {
            return Ok(Some((name, 0)));
        }
        if let Some(digits) = count
            .strip_suffix(" turns")
            .or_else(|| count.strip_suffix(" turn"))
            && !digits.is_empty()
            && digits.bytes().all(|b| b.is_ascii_digit())
        {
            return Ok(Some((name, digits.parse().map_err(|_| invalid())?)));
        }
    }
    Ok(None)
}

fn content(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Array(items) => items
            .iter()
            .filter(|b| b["type"] == "text")
            .filter_map(|b| b["text"].as_str())
            .collect(),
        _ => String::new(),
    }
}
