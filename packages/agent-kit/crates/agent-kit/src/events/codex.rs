//! Native Codex subagent observations. Scope each reader to one
//! authorized app-server connection. No prompt or tool result is retained.
use super::{Outcome, Value, codex_spawn, identifier};
use std::collections::BTreeMap;

fn scoped(row: &Value, parent: &str) -> bool {
    row.get("threadId").is_none_or(|id| id == parent)
        && row["item"]
            .get("senderThreadId")
            .is_none_or(|id| id == parent)
        && row["item"]["id"].as_str().and_then(identifier).is_some()
        && row["turnId"].as_str().and_then(identifier).is_some()
}

/// Observe only explicit lifecycle evidence. A completed spawn call is
/// not a completed child. Sending a message is not proof of a new turn.
fn observe<'a>(parent: &str, row: &'a Value, mut record: impl FnMut(&'a str, Outcome)) {
    if !scoped(row, parent) {
        return;
    }
    let item = &row["item"];
    match item["type"].as_str() {
        Some("subAgentActivity") => {
            let Some(child) = item["agentThreadId"].as_str().and_then(identifier) else {
                return;
            };
            let state = match item["kind"].as_str() {
                Some("started") => Outcome::Incomplete,
                Some("completed") => Outcome::Completed,
                Some("interrupted") => Outcome::Interrupted,
                _ => return,
            };
            if child != parent {
                record(child, state);
            }
        }
        Some("collabAgentToolCall") if item["senderThreadId"] == parent => {
            let Some(states) = item["agentsStates"].as_object().filter(|v| v.len() <= 32) else {
                return;
            };
            for (child, state) in states {
                if child == parent || identifier(child).is_none() {
                    continue;
                }
                let outcome = match state["status"].as_str() {
                    Some("pendingInit" | "running") => Outcome::Incomplete,
                    Some("completed") => Outcome::Completed,
                    Some("interrupted") => Outcome::Interrupted,
                    Some("errored" | "notFound") => Outcome::Failed,
                    Some("shutdown") => Outcome::Cancelled,
                    _ => continue,
                };
                record(child, outcome);
            }
        }
        _ => {}
    }
}

/// Latest reported outcome per explicit child ID in a newest-first
/// page from the selected parent. An active observation masks older ends.
/// Join only against a verified parent-child link.
#[must_use]
pub fn outcomes<'a>(parent: &str, newest_first: &'a [Value]) -> BTreeMap<&'a str, Outcome> {
    let mut result = BTreeMap::new();
    if identifier(parent).is_some() {
        for row in newest_first {
            observe(parent, row, |child, status| {
                result.entry(child).or_insert(status);
            });
        }
    }
    result
}

/// Scope all four identifiers to one native connection. Use application
/// IDs for persistence and display.
pub struct Link {
    pub parent: String,
    pub parent_turn: String,
    pub child: String,
    pub child_turn: String,
}

/// A parent task can settle before the child turn. The final turn change
/// may cause the subscriber to close immediately.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Change {
    Task(Outcome),
    ChildRoot(Outcome),
    ChildIdle,
    ParentNode(Outcome),
    Terminal(Outcome),
}

/// Track one native child turn independently of the parent's lifetime.
pub struct Child {
    link: Link,
    task: Outcome,
    closing: Option<Outcome>,
    published: usize,
}

impl Child {
    /// Bind a verified parent history item or item notification's params
    /// to an explicit child turn start. The two can arrive in either order.
    #[must_use]
    pub fn start(parent: &str, row: &Value, started: &Value) -> Option<Self> {
        identifier(parent)?;
        if !scoped(row, parent) || started["method"] != "turn/started" {
            return None;
        }
        let params = &started["params"];
        let child = identifier(params["threadId"].as_str()?)?;
        let child_turn = identifier(params["turn"]["id"].as_str()?)?;
        let item = &row["item"];
        let launched = item["type"] == "subAgentActivity"
            && item["kind"] == "started"
            && item["agentThreadId"] == child;
        if child == parent
            || !(launched
                || codex_spawn(row, parent).is_some_and(|spawn| spawn.receivers.contains(&child)))
        {
            return None;
        }
        Some(Self {
            link: Link {
                parent: parent.into(),
                parent_turn: row["turnId"].as_str()?.into(),
                child: child.into(),
                child_turn: child_turn.into(),
            },
            task: Outcome::Incomplete,
            closing: None,
            published: 0,
        })
    }

    #[must_use]
    pub fn link(&self) -> &Link {
        &self.link
    }

    /// Apply a matching notification. Returns false for unrelated or
    /// repeated events. Publish each change before acknowledging it. On
    /// failure retry the same frame with the same instance and an idempotent
    /// sink. A stop request alone does not produce a terminal event.
    ///
    /// # Errors
    /// Propagates publication failure without advancing past that change.
    pub fn receive<E>(
        &mut self,
        frame: &Value,
        mut publish: impl FnMut(&Link, Change) -> Result<(), E>,
    ) -> Result<bool, E> {
        let params = &frame["params"];
        let link = &self.link;
        if frame["method"] == "item/completed"
            && self.closing.is_none()
            && params["threadId"] == link.parent
            && params["turnId"] == link.parent_turn
        {
            let mut reported = None;
            observe(&link.parent, params, |id, status| {
                if id == link.child {
                    reported = Some(status);
                }
            });
            if let Some(status) = reported
                && self.task == Outcome::Incomplete
                && status != self.task
            {
                publish(link, Change::Task(status))?;
                self.task = status;
                return Ok(true);
            }
            return Ok(false);
        }
        if frame["method"] != "turn/completed"
            || params["threadId"] != link.child
            || params["turn"]["id"] != link.child_turn
        {
            return Ok(false);
        }
        let outcome = match params["turn"]["status"].as_str() {
            Some("completed") => Outcome::Completed,
            Some("interrupted") => Outcome::Interrupted,
            Some("failed") => Outcome::Failed,
            _ => return Ok(false),
        };
        if *self.closing.get_or_insert(outcome) != outcome {
            return Ok(false);
        }
        let changes = [
            Change::ChildRoot(outcome),
            Change::ChildIdle,
            Change::ParentNode(outcome),
            Change::Terminal(outcome),
        ];
        if self.published == changes.len() {
            return Ok(false);
        }
        for change in &changes[self.published..] {
            publish(link, *change)?;
            self.published += 1;
        }
        Ok(true)
    }
}
