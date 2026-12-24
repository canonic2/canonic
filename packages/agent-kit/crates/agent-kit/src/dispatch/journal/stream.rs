//! Settle a broken provider event stream using only persisted work.
//! Hold the thread lock across the read and every write attempt.
use super::{Record, Snapshot, Thread};
use crate::{Error, Result, dispatch::Binding};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

/// Verified by the host against the first provider turn of this attempt.
/// The record is the last committed prefix of the active journal.
pub struct Root<'a> {
    pub binding: &'a Binding,
    pub provider_turn: &'a str,
    pub stored: &'a Record,
}

#[derive(PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Reply {
        message: String,
    },
    Reasoning,
    Compaction {
        node: String,
        native: String,
    },
    /// A compaction with no dedicated node, or no recorded native ID.
    SharedCompaction,
    Other,
}

#[derive(PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Pending,
    Running,
    Waiting,
    Completed,
    Failed,
    Interrupted,
}

impl Status {
    fn open(&self) -> bool {
        matches!(self, Self::Pending | Self::Running | Self::Waiting)
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Step {
    pub attempt: u64,
    pub provider_turn: String,
    pub item: String,
    pub kind: Kind,
    pub status: Status,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NodeKind {
    Reply,
    Reasoning,
    Other { native: Option<String> },
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Node {
    pub attempt: u64,
    pub provider_turn: String,
    pub id: String,
    pub kind: NodeKind,
    pub status: Status,
}

/// Include only stored assistant messages for this authorized thread.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Assistant {
    pub attempt: u64,
    pub id: String,
    pub streaming: bool,
}

/// Read a bounded set of stored rows. On output each list includes only
/// changes to existing records. Text is never part of a change.
#[derive(Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Projection {
    pub steps: Vec<Step>,
    pub nodes: Vec<Node>,
    pub messages: Vec<Assistant>,
}

/// One failed ingestion. Retain this value for retries of a rejected
/// write. Reconcile ambiguous commits with storage before doing anything else.
pub struct Failure<'a, S> {
    thread: &'a mut Thread<S>,
    journal: Snapshot,
    provider_turn: String,
    warned: bool,
}

fn invalid() -> Error {
    Error::Conflict("Stale or inconsistent provider stream".into())
}

fn valid(id: &str) -> bool {
    !id.trim().is_empty() && !id.contains(char::is_control)
}

impl Projection {
    fn interrupt(mut self, attempt: u64, provider_turn: &str) -> Result<Self> {
        self.steps.retain(|item| {
            item.attempt == attempt
                && item.provider_turn == provider_turn
                && item.status.open()
                && item.kind != Kind::Other
        });
        let mut ids = BTreeSet::new();
        let mut replies = BTreeSet::new();
        let mut compactions = BTreeSet::new();
        for step in &mut self.steps {
            if !valid(&step.item) || !ids.insert(&step.item) {
                return Err(invalid());
            }
            match &step.kind {
                Kind::Reply { message } => {
                    if !valid(message) {
                        return Err(invalid());
                    }
                    replies.insert(message);
                }
                Kind::Compaction { node, native } => {
                    if !valid(node) || !valid(native) {
                        return Err(invalid());
                    }
                    compactions.insert((node, native));
                }
                Kind::SharedCompaction | Kind::Reasoning | Kind::Other => {}
            }
            step.status = Status::Interrupted;
        }
        self.messages
            .retain(|m| m.attempt == attempt && m.streaming && replies.contains(&m.id));
        self.nodes.retain(|node| {
            node.attempt == attempt
                && node.provider_turn == provider_turn
                && node.status.open()
                && match &node.kind {
                    NodeKind::Reply | NodeKind::Reasoning => true,
                    NodeKind::Other { native } => native
                        .as_ref()
                        .is_some_and(|key| compactions.contains(&(&node.id, key))),
                }
        });
        ids.clear();
        for message in &mut self.messages {
            if !ids.insert(&message.id) {
                return Err(invalid());
            }
            message.streaming = false;
        }
        ids.clear();
        for node in &mut self.nodes {
            if !valid(&node.id) || !ids.insert(&node.id) {
                return Err(invalid());
            }
            node.status = Status::Interrupted;
        }
        Ok(self)
    }
}

impl<S> Thread<S> {
    /// Call only on failed event ingestion. Block steering and restart.
    /// Dropping the ticket leaves the turn stopped for reconciliation.
    ///
    /// # Errors
    /// Rejects stale attempts, foreign bindings and uncommitted journal input.
    pub fn stream_failed(&mut self, root: &Root<'_>) -> Result<Failure<'_, S>> {
        let saved = root.stored;
        let active = self.current(saved.id).map_err(|_| invalid())?;
        if root.binding != &active.binding
            || !valid(root.provider_turn)
            || saved.checkpoint.is_some()
            || saved.messages.is_empty()
            || saved.messages.len() > active.record.messages.len()
            || saved
                .messages
                .iter()
                .zip(&active.record.messages)
                .any(|(a, b)| a.role != b.role || a.text != b.text)
        {
            return Err(invalid());
        }
        let mut journal = self.snapshot_with(None);
        journal.history.push(saved.clone());
        self.begin_stop(saved.id).map_err(|_| invalid())?;
        Ok(Failure {
            thread: self,
            journal,
            provider_turn: root.provider_turn.to_owned(),
            warned: false,
        })
    }
}

impl<S> Failure<'_, S> {
    /// Supply a fresh bounded read for each attempt. In one transaction
    /// compare the source revisions and persist the failed run, journal and
    /// only the changed metadata. Never insert a missing row.
    ///
    /// If the read fails, report it once across retries and pass no changes
    /// to the write callback. Reconcile these steps separately.
    ///
    /// # Errors
    /// A rejected write leaves settlement pending. A confirmed settlement
    /// cannot be repeated.
    pub fn commit(
        &mut self,
        stored: Result<Projection>,
        unavailable: impl FnOnce(),
        persist: impl FnOnce(&Snapshot, Option<&Projection>) -> Result<()>,
    ) -> Result<()> {
        let current = self.thread.active.as_ref().ok_or_else(invalid)?;
        let changes = stored
            .and_then(|state| state.interrupt(current.record.id, &self.provider_turn))
            .ok();
        if changes.is_none() && !self.warned {
            self.warned = true;
            unavailable();
        }
        persist(&self.journal, changes.as_ref())?;
        self.thread.active = None;
        self.thread.continuation = None;
        self.thread.history = std::mem::take(&mut self.journal.history);
        Ok(())
    }
}
