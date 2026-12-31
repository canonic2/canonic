//! Asynchronous agent messages carry questions without a server RPC to answer.
use super::{Result, Turn, error};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

const LIMIT: usize = 64 * 1024;

/// A message can contain multiple questions, each with optional suggestions.
#[derive(Deserialize, Serialize, PartialEq, Eq)]
pub struct QuestionItem {
    pub title: String,
    pub options: Option<Vec<String>>,
}

/// Delivery of a host-composed answer. Only pending messages may be answered.
/// An unconfirmed send must never be retried automatically.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Delivery {
    Pending,
    Dismissed,
    Unconfirmed,
    Steered,
    Rejected,
}

/// A private, nonblocking message. Keys are opaque and local to the conversation.
pub struct DeferredQuestion {
    key: String,
    thread: String,
    turn: String,
    item: String,
    questions: Vec<QuestionItem>,
    delivery: Delivery,
    expected: Option<String>,
    bytes: usize,
}

impl DeferredQuestion {
    #[must_use]
    pub fn key(&self) -> &str {
        &self.key
    }

    #[must_use]
    pub fn questions(&self) -> &[QuestionItem] {
        &self.questions
    }

    #[must_use]
    pub fn delivery(&self) -> Delivery {
        self.delivery
    }

    /// Native origin for hosts that persist or reconcile messages.
    #[must_use]
    pub fn origin(&self) -> (&str, &str, &str) {
        (&self.thread, &self.turn, &self.item)
    }
}

fn invalid() -> super::Error {
    error(
        "agent_async_question",
        "Invalid or oversized asynchronous question or answer",
    )
}

#[derive(Default)]
pub(crate) struct Inbox(Vec<DeferredQuestion>);

impl Inbox {
    pub(super) fn observe(&mut self, thread: &str, turn: &str, item: &Value) -> Result<()> {
        let id = item["id"]
            .as_str()
            .filter(|s| !s.trim().is_empty() && s.len() <= 512)
            .ok_or_else(invalid)?;
        let bytes = serde_json::to_vec(&item["questions"])
            .map_err(|_| invalid())?
            .len();
        if bytes > LIMIT || turn.len() > 512 || turn.trim().is_empty() {
            return Err(invalid());
        }
        let questions: Vec<QuestionItem> =
            serde_json::from_value(item["questions"].clone()).map_err(|_| invalid())?;
        if questions.is_empty()
            || questions.len() > 32
            || questions.iter().any(|q| {
                q.title.trim().is_empty()
                    || q.options.as_ref().is_some_and(|labels| {
                        labels.len() > 128 || labels.iter().any(|label| label.trim().is_empty())
                    })
            })
        {
            return Err(invalid());
        }
        if let Some(previous) = self.0.iter().find(|m| m.origin() == (thread, turn, id)) {
            return if previous.questions == questions {
                Ok(())
            } else {
                Err(invalid())
            };
        }
        if self.0.len() >= 32 || self.0.iter().map(|m| m.bytes).sum::<usize>() + bytes > LIMIT {
            return Err(invalid());
        }
        let mut nonce = [0; 16];
        getrandom::fill(&mut nonce).map_err(|_| invalid())?;
        self.0.push(DeferredQuestion {
            key: format!("async-{:032x}", u128::from_be_bytes(nonce)),
            thread: thread.into(),
            turn: turn.into(),
            item: id.into(),
            questions,
            bytes,
            delivery: Delivery::Pending,
            expected: None,
        });
        Ok(())
    }

    pub(crate) fn messages(&self) -> &[DeferredQuestion] {
        &self.0
    }

    pub(crate) fn dismiss(&mut self, key: &str) -> bool {
        let Some(message) = self
            .0
            .iter_mut()
            .find(|m| m.key == key && m.delivery == Delivery::Pending)
        else {
            return false;
        };
        message.delivery = Delivery::Dismissed;
        true
    }

    #[cfg(all(unix, feature = "runtime"))]
    pub(crate) fn continued(mut self) -> Self {
        self.0.retain(|m| m.delivery == Delivery::Pending);
        self
    }

    pub(super) fn acknowledge(&mut self, frame: &Value) -> bool {
        let Some(id) = frame["id"]
            .as_str()
            .filter(|_| frame.get("method").is_none())
        else {
            return false;
        };
        let Some(message) = self
            .0
            .iter_mut()
            .find(|m| m.key == id && m.expected.is_some())
        else {
            return false;
        };
        let expected = message.expected.take();
        message.delivery = match (frame.get("result"), frame.get("error")) {
            (Some(r), None) if r["turnId"].as_str() == expected.as_deref() => Delivery::Steered,
            (None, Some(e)) if e.is_object() => Delivery::Rejected,
            _ => Delivery::Unconfirmed,
        };
        true
    }
}

impl Turn {
    /// Questions that never park the agent. They remain available after
    /// completion, separately from approvals and final answer text.
    #[must_use]
    pub fn async_questions(&self) -> &[DeferredQuestion] {
        self.inbox.messages()
    }

    /// Dismiss a pending message locally without sending anything.
    pub fn dismiss_question(&mut self, key: &str) -> bool {
        self.inbox.dismiss(key)
    }

    /// Reserve a pending answer once, returning a private native frame for
    /// the active turn. The host chooses the entire answer text. Feed replies
    /// through `advance`. Late completion leaves an ambiguous send unconfirmed.
    /// No active target or pending key returns none.
    ///
    /// # Errors
    /// Refuses blank, invalid or oversized answer text before reservation.
    pub fn steer_question(&mut self, key: &str, answer: &str) -> Result<Option<Value>> {
        let Some((thread, turn)) = self
            .protocol
            .active_codex_turn()
            .filter(|_| self.outcome.is_none())
        else {
            return Ok(None);
        };
        let Some(message) = self
            .inbox
            .0
            .iter_mut()
            .find(|m| m.key == key && m.thread == thread && m.delivery == Delivery::Pending)
        else {
            return Ok(None);
        };
        if answer.trim().is_empty() || answer.len() > LIMIT || answer.contains('\0') {
            return Err(invalid());
        }
        message.delivery = Delivery::Unconfirmed;
        message.expected = Some(turn.into());
        Ok(Some(json!({"id":key,"method":"turn/steer","params":{
            "threadId":thread,"expectedTurnId":turn,
            "input":[{"type":"text","text":answer,"text_elements":[]}]
        }})))
    }
}
