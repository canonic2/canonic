//! Antigravity uses `session/request_permission` both for questions and
//! tool approvals. Always check the request on its original connection.

use super::{Result, Value, invalid, protocol};
use crate::acp::permission::selected;
use std::collections::BTreeSet;

#[derive(Clone, Copy, Eq, PartialEq, Debug)]
pub enum Purpose {
    Question,
    Approval,
}

/// A server-provided value and its display fields. Treat the text as
/// untrusted input, including warnings and titles.
pub struct Choice<'a> {
    pub id: &'a str,
    pub label: &'a str,
    pub kind: &'a str,
    pub warning: Option<&'a str>,
}

pub struct Request<'a> {
    pub tool: &'a str,
    pub title: Option<&'a str>,
    purpose: Purpose,
    choices: Vec<Choice<'a>>,
}

fn display(value: &Value) -> Option<&str> {
    value.as_str().map(str::trim).filter(|s| !s.is_empty())
}

impl<'a> Request<'a> {
    /// Inspect the params of a private ACP permission request.
    ///
    /// # Errors
    /// Refuses a different session, malformed fields and ambiguous option IDs. Questions
    /// must have one-shot options and cannot carry a proposed tool input.
    pub fn parse(session: &str, params: &'a Value) -> Result<Self> {
        if params["sessionId"] != protocol::id(session)? {
            return Err(invalid());
        }
        let call = &params["toolCall"];
        let tool = protocol::id(call["toolCallId"].as_str().ok_or_else(invalid)?)?;
        let purpose = if tool.starts_with("interaction_") {
            let neutral = call["kind"].is_null() || call["kind"] == "other";
            let empty = call["rawInput"].is_null()
                || call["rawInput"]
                    .as_object()
                    .is_some_and(serde_json::Map::is_empty);
            if !neutral || !empty {
                return Err(invalid());
            }
            Purpose::Question
        } else {
            Purpose::Approval
        };
        let mut choices = Vec::new();
        let mut ids = BTreeSet::new();
        for option in params["options"].as_array().ok_or_else(invalid)? {
            let id = protocol::id(option["optionId"].as_str().ok_or_else(invalid)?)?;
            if !ids.insert(id) {
                return Err(invalid());
            }
            let details = &option["_meta"]["agy.security.warning"];
            let warning = display(&details["message"]).or_else(|| display(&details["title"]));
            let kind = protocol::id(option["kind"].as_str().ok_or_else(invalid)?)?;
            if purpose == Purpose::Question && kind != "allow_once" {
                return Err(invalid());
            }
            choices.push(Choice {
                id,
                label: display(&option["name"]).unwrap_or(id),
                kind,
                warning,
            });
        }
        if choices.is_empty() {
            return Err(invalid());
        }
        Ok(Self {
            tool,
            title: display(&call["title"]),
            purpose,
            choices,
        })
    }

    #[must_use]
    pub fn purpose(&self) -> Purpose {
        self.purpose
    }

    #[must_use]
    pub fn choices(&self) -> &[Choice<'a>] {
        &self.choices
    }

    /// Resolve a question by exact ID, then by an unambiguous label.
    /// Never use a display label for tool approval.
    ///
    /// # Errors
    /// Rejects approvals, missing options and ambiguous labels.
    pub fn answer(&self, answer: &str) -> Result<Value> {
        if self.purpose != Purpose::Question {
            return Err(invalid());
        }
        if let Some(choice) = self.choices.iter().find(|item| item.id == answer) {
            return Ok(selected(choice.id));
        }
        let mut named = self.choices.iter().filter(|item| item.label == answer);
        let choice = named.next().ok_or_else(invalid)?;
        if named.next().is_some() {
            return Err(invalid());
        }
        Ok(selected(choice.id))
    }

    /// Bind a reviewed permission ID to its exact native scope.
    /// Selecting an always option can persist beyond the current request.
    ///
    /// # Errors
    /// Rejects questions and any mismatch of ID or scope.
    pub fn decide(&self, id: &str, scope: &str) -> Result<Value> {
        if self.purpose != Purpose::Approval
            || !matches!(
                scope,
                "allow_once" | "allow_always" | "reject_once" | "reject_always"
            )
            || !self.choices.iter().any(|c| c.id == id && c.kind == scope)
        {
            return Err(invalid());
        }
        Ok(selected(id))
    }
}
