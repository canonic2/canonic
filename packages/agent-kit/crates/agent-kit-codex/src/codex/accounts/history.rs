use super::{Client, Operation, Result, Value, invalid, json, text};
use crate::codex::{history::Injection, workspace::label};
use std::collections::BTreeMap;

/// Whether the installed server keeps additional context after compaction.
/// Hosts can override version-based detection for vendor builds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Retention {
    KeepsContext,
    DropsContext,
}

impl Retention {
    /// Choose only after determining the server's actual version. Unknown
    /// versions require an explicit host choice.
    #[must_use]
    pub fn codex(major: u64, minor: u64) -> Self {
        if major == 0 && minor < 171 {
            Self::DropsContext
        } else {
            Self::KeepsContext
        }
    }
}

/// A matching turn ended. Recheck authorization before writing any context.
pub struct Compacted {
    pub thread: String,
    pub turn: String,
    pub status: String,
    pub saw_compaction: bool,
}

impl Compacted {
    /// A marker alone is insufficient. Restoring mid-turn can cause the
    /// provider to sample again. Consume the receipt to make a single decision.
    #[must_use]
    pub fn restoration(self, policy: Retention, context: Injection) -> Option<(String, Injection)> {
        (policy == Retention::DropsContext && self.saw_compaction && self.status == "completed")
            .then_some((self.thread, context))
    }
}

pub(super) struct Compaction {
    thread: String,
    turn: Option<String>,
    marked: bool,
    status: Option<String>,
    pub(super) accepted: bool,
}

impl Compaction {
    pub(super) fn observe(&mut self, frame: &Value) -> Result<()> {
        let params = &frame["params"];
        if params["threadId"] != self.thread || self.status.is_some() {
            return Ok(());
        }
        match frame["method"].as_str() {
            Some("turn/started") => {
                let id = text(&params["turn"]["id"])?;
                label(id)?;
                if self.turn.as_deref().is_some_and(|current| current != id) {
                    return Err(invalid());
                }
                self.turn = Some(id.into());
            }
            Some("item/completed")
                if params["item"]["type"] == "contextCompaction"
                    && self
                        .turn
                        .as_deref()
                        .is_some_and(|id| params["turnId"] == id) =>
            {
                self.marked = true;
            }
            Some("turn/completed")
                if self
                    .turn
                    .as_deref()
                    .is_some_and(|id| params["turn"]["id"] == id) =>
            {
                let status = text(&params["turn"]["status"])?;
                label(status)?;
                self.status = Some(status.into());
            }
            _ => {}
        }
        Ok(())
    }
}

/// A feedback request for review. May disclose the selected conversation,
/// logs, additional local files and application tags to the provider.
pub struct Feedback {
    pub thread: String,
    pub classification: String,
    pub reason: Option<String>,
    pub include_logs: bool,
    pub extra_log_files: Vec<String>,
    pub tags: BTreeMap<String, String>,
}

/// Private provider receipt. The returned ID can differ from the input thread.
pub struct Receipt {
    pub id: String,
    pub prompt_hash: Option<String>,
}

impl Receipt {
    pub(super) fn parse(data: &Value) -> Result<Self> {
        let id = text(&data["threadId"])?;
        label(id)?;
        let prompt_hash = match &data["promptHash"] {
            Value::Null => None,
            hash => Some(text(hash)?.to_owned()),
        };
        Ok(Self {
            id: id.into(),
            prompt_hash,
        })
    }
}

impl Client {
    fn idle_thread(&self, thread: &str) -> Result<()> {
        label(thread)?;
        if !self.pending.is_empty() || !self.idle() || self.phase != super::Phase::Ready {
            return Err(invalid());
        }
        Ok(())
    }

    /// Append approved items on an idle native thread. Wait for a matching
    /// `Reply::Injected` before sending a turn. Never retry ambiguous delivery.
    ///
    /// # Errors
    /// Requires a ready idle connection, a target and a bounded frame.
    pub fn inject_history(&mut self, thread: &str, history: Injection) -> Result<Value> {
        self.idle_thread(thread)?;
        self.request(Operation::Inject, Some(history.params(thread)?))
    }

    /// Request native compaction on a loaded idle thread. The host must
    /// serialize starts for this thread. Continue feeding raw notifications
    /// even if they precede the reply. Drop the client on interrupted start.
    ///
    /// # Errors
    /// Rejects missing IDs, busy connections and overlapping compaction.
    pub fn compact(&mut self, thread: &str) -> Result<Value> {
        self.idle_thread(thread)?;
        let frame = self.request(Operation::Compact, Some(json!({"threadId":thread})))?;
        self.compaction = Some(Compaction {
            thread: thread.into(),
            turn: None,
            marked: false,
            status: None,
            accepted: false,
        });
        Ok(frame)
    }

    /// Track potential automatic compaction in an already bound turn.
    /// No command is sent. The host forwards native frames to `receive`.
    ///
    /// # Errors
    /// Requires a ready, idle client and nonempty native identities.
    pub fn watch_compaction(&mut self, thread: &str, turn: &str) -> Result<()> {
        self.idle_thread(thread)?;
        label(turn)?;
        self.compaction = Some(Compaction {
            thread: thread.into(),
            turn: Some(turn.into()),
            marked: false,
            status: None,
            accepted: true,
        });
        Ok(())
    }

    /// Take the result once after both acceptance and the matching turn end.
    /// Interleaved native frames remain available as `Event::Other`.
    pub fn take_compaction(&mut self) -> Option<Compacted> {
        let attempt = self.compaction.as_ref()?;
        if !attempt.accepted || attempt.status.is_none() {
            return None;
        }
        let attempt = self.compaction.take()?;
        Some(Compacted {
            thread: attempt.thread,
            turn: attempt.turn?,
            status: attempt.status?,
            saw_compaction: attempt.marked,
        })
    }

    /// Review the exact private parameters before preparing a feedback upload.
    /// Refusal leaves the connection idle. Only send the returned request once.
    ///
    /// # Errors
    /// Rejects invalid or oversized fields, extra files without log consent,
    /// unavailable connections and declined requests.
    pub fn feedback(
        &mut self,
        feedback: Feedback,
        approve: impl FnOnce(&Value) -> bool,
    ) -> Result<Value> {
        self.idle_thread(&feedback.thread)?;
        label(&feedback.classification)?;
        let mut params = json!({"threadId":feedback.thread,"classification":feedback.classification,
            "includeLogs":feedback.include_logs});
        if let Some(reason) = feedback.reason {
            params["reason"] = Value::String(reason);
        }
        if !feedback.extra_log_files.is_empty() {
            if !feedback.include_logs {
                return Err(invalid());
            }
            for file in &feedback.extra_log_files {
                label(file)?;
            }
            params["extraLogFiles"] = json!(feedback.extra_log_files);
        }
        if !feedback.tags.is_empty() {
            params["tags"] = json!(feedback.tags);
        }
        super::bounded(&params)?;
        if !approve(&params) {
            return Err(crate::relay::error(
                "codex_feedback_declined",
                "Feedback upload declined",
            ));
        }
        self.request(Operation::Feedback, Some(params))
    }
}
