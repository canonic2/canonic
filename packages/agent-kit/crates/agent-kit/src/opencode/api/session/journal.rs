use super::{Delivery, Error, Input, Request, Session, identifier, operation};
use serde::{Deserialize, Serialize};
use serde_json::Value;

const MAX_SEQ: u64 = 9_007_199_254_740_991;

/// Outcome of the first execution to end after the input was delivered.
/// The execution may have consumed several inputs.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Outcome {
    Succeeded,
    Failed,
    Interrupted,
}

/// State of a compaction message. This is distinct from the
/// execution outcome. Native checkpoints and diagnostics are private.
pub enum Compaction<'a> {
    Running,
    Completed {
        summary: &'a str,
        native: Option<&'a Value>,
    },
    Failed(&'a Value),
}

impl<'a> Compaction<'a> {
    /// Read an automatic checkpoint from the selected session's context
    /// or history. The server also uses this reason for overflow recovery.
    /// Use the original input journal for manual requests.
    ///
    /// # Errors
    /// Rejects missing IDs, manual compactions and malformed records.
    pub fn automatic(info: &'a Value) -> Result<Self, Error> {
        identifier(&info["id"], "msg")?;
        if info["type"] != "compaction" || info["reason"] != "auto" {
            return Err(Error::Response);
        }
        Self::decode(info)
    }

    fn decode(info: &'a Value) -> Result<Self, Error> {
        match info["status"].as_str() {
            Some("running") => Ok(Self::Running),
            Some("completed") => {
                let native = info.get("native");
                let summary = info["summary"].as_str().ok_or(Error::Response)?;
                if native.is_some_and(|value| !value.is_object())
                    || (native.is_none() && summary.trim().is_empty())
                {
                    return Err(Error::Response);
                }
                Ok(Self::Completed { summary, native })
            }
            Some("failed") if info["error"].is_object() => Ok(Self::Failed(&info["error"])),
            _ => Err(Error::Response),
        }
    }
}

/// Projection of one message from the durable log, independent of whether a
/// request was acknowledged. A sync marker by itself proves no delivery.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Progress {
    Unconfirmed,
    Pending(Delivery),
    Cancelled,
    Delivered,
    Finished(Outcome),
    Deleted,
}

/// Application-owned checkpoint. Store privately with its server and tenant.
/// A receipt, client disconnect or a wait returning never advances this state.
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Journal {
    session: String,
    message: String,
    input: Input,
    after: Option<u64>,
    progress: Progress,
}

impl Journal {
    pub(super) fn new(session: &str, message: &str, input: Input) -> Self {
        Self {
            session: session.into(),
            message: message.into(),
            input,
            after: None,
            progress: Progress::Unconfirmed,
        }
    }

    #[must_use]
    pub fn session(&self) -> &str {
        &self.session
    }

    #[must_use]
    pub fn message(&self) -> &str {
        &self.message
    }

    #[must_use]
    pub fn input(&self) -> Input {
        self.input
    }

    #[must_use]
    pub fn after(&self) -> Option<u64> {
        self.after
    }

    #[must_use]
    pub fn progress(&self) -> Progress {
        self.progress
    }

    pub(super) fn check_identity(&self) -> Result<(), Error> {
        if self.after.is_some_and(|n| n > MAX_SEQ) {
            return Err(Error::Parameters);
        }
        for (value, prefix) in [(&self.session, "ses"), (&self.message, "msg_")] {
            identifier(&Value::String(value.clone()), prefix).map_err(|_| Error::Parameters)?;
        }
        Ok(())
    }

    /// After confirmed delivery, read the manual compaction message
    /// using the original request ID on this session and server.
    ///
    /// # Errors
    /// Rejects non-compaction requests, invalid identities or a missing
    /// delivery. Neither a receipt nor an idle session proves delivery.
    pub fn compaction_operation(&self) -> Result<(&'static str, Value), Error> {
        self.check_manual()?;
        Ok((
            "session.message.get",
            serde_json::json!({"sessionID":self.session,"messageID":self.message}),
        ))
    }

    fn check_manual(&self) -> Result<(), Error> {
        self.check_identity()?;
        if self.input != Input::Compaction
            || !matches!(self.progress, Progress::Delivered | Progress::Finished(_))
        {
            return Err(Error::Parameters);
        }
        Ok(())
    }

    /// Inspect the unwrapped message from the same session. A completed
    /// native compaction can have an empty summary. Recheck the model
    /// before reusing any provider-specific state.
    ///
    /// # Errors
    /// Rejects missing delivery, another ID, automatic compaction and
    /// malformed outcomes.
    pub fn compaction<'a>(&self, info: &'a Value) -> Result<Compaction<'a>, Error> {
        self.check_manual()?;
        if info["id"] != self.message || info["type"] != "compaction" || info["reason"] != "manual"
        {
            return Err(Error::Response);
        }
        Compaction::decode(info)
    }

    /// Prepare a generated SDK log stream at the last committed sequence.
    /// Pass each item to [`Self::accept`]. A finite read must observe one
    /// matching sync marker before completion.
    ///
    /// # Errors
    /// Rejects invalid restored identifiers and unsupported cursors.
    pub fn log_operation(&self, follow: bool) -> Result<(&'static str, Value), Error> {
        self.check_identity()?;
        let mut input = serde_json::json!({"sessionID":self.session,"follow":follow});
        if let Some(seq) = self.after {
            input["after"] = seq.into();
        }
        Ok(("experimental.session.log", input))
    }

    /// Read from the beginning or resume after the last committed sequence.
    /// The server's volatile events cannot be used to advance this cursor.
    ///
    /// # Errors
    /// Refuses a different session or incompatible log endpoint.
    pub fn read(&self, session: &Session<'_>, follow: bool) -> Result<Request, Error> {
        self.check_identity()?;
        if self.session != session.id() {
            return Err(Error::Parameters);
        }
        let mut query = vec![("follow".into(), follow.to_string())];
        if let Some(n) = self.after {
            query.push(("after".into(), n.to_string()));
        }
        operation(
            session.request("experimental.session.log", &[], query, None)?,
            "GET",
        )
    }

    /// Fold one decoded log item. Publish the event's effects and checkpoint
    /// together, comparing the old checkpoint to durable storage. Return true
    /// for a matching sync barrier. On failure abandon this stream and resume
    /// from the latest durable checkpoint.
    ///
    /// # Errors
    /// Rejects gaps, repeats, scope mismatches, impossible transitions and a
    /// refused commit. On failure the previous checkpoint remains unchanged.
    pub fn accept(
        &mut self,
        event: &Value,
        commit: impl FnOnce(&Self, &Self) -> bool,
    ) -> Result<bool, Error> {
        let kind = event["type"].as_str().ok_or(Error::Response)?;
        if kind == "log.synced" {
            let cursor = event
                .get("seq")
                .map(|n| n.as_u64().ok_or(Error::Response))
                .transpose()?;
            if event["aggregateID"] != self.session || self.after != cursor {
                return Err(Error::Response);
            }
            return Ok(true);
        }
        identifier(&event["id"], "evt_")?;
        let stamp = &event["durable"];
        let seq = stamp["seq"].as_u64().ok_or(Error::Response)?;
        let data = &event["data"];
        if !kind.starts_with("session.")
            || stamp["aggregateID"] != self.session
            || data["sessionID"] != self.session
            || seq > MAX_SEQ
            || self
                .after
                .map_or(seq > 1, |n| n.checked_add(1) != Some(seq))
        {
            return Err(Error::Response);
        }
        let mut next = self.clone();
        next.progress = self.project(kind, data)?;
        next.after = Some(seq);
        if !commit(self, &next) {
            return Err(Error::Transport);
        }
        *self = next;
        Ok(false)
    }

    fn project(&self, kind: &str, data: &Value) -> Result<Progress, Error> {
        let current = self.progress;
        if kind.starts_with("session.inbox.") {
            if identifier(&data["inboxID"], "msg_")? != self.message {
                return Ok(current);
            }
            let pending = matches!(current, Progress::Pending(_));
            return match kind {
                "session.inbox.enqueued"
                    if current == Progress::Unconfirmed
                        && data["item"]["type"] == self.input.wire() =>
                {
                    Ok(Progress::Pending(Delivery::parse(
                        &data["item"]["delivery"],
                    )?))
                }
                "session.inbox.delivery.changed" if pending => {
                    Ok(Progress::Pending(Delivery::parse(&data["delivery"])?))
                }
                "session.inbox.cancelled" if pending => Ok(Progress::Cancelled),
                "session.inbox.delivered" if pending => Ok(Progress::Delivered),
                _ => Err(Error::Response),
            };
        }
        if matches!(
            current,
            Progress::Cancelled | Progress::Finished(_) | Progress::Deleted
        ) {
            return Ok(current);
        }
        if kind == "session.deleted" {
            return Ok(Progress::Deleted);
        }
        if current != Progress::Delivered {
            return Ok(current);
        }
        Ok(match kind {
            "session.execution.succeeded" => Progress::Finished(Outcome::Succeeded),
            "session.execution.failed" => Progress::Finished(Outcome::Failed),
            "session.execution.interrupted" => Progress::Finished(Outcome::Interrupted),
            _ => current,
        })
    }
}

/// One connection to the session log. Discard the decoder on disconnect.
/// Resume with the journal's committed sequence, never the SSE event ID.
#[cfg(feature = "sessions")]
pub struct Stream<'a> {
    journal: &'a mut Journal,
    decoder: crate::sessions::sse::Decoder,
    synced: bool,
}

#[cfg(feature = "sessions")]
impl Journal {
    #[must_use]
    pub fn stream(&mut self) -> Stream<'_> {
        Stream {
            journal: self,
            decoder: crate::sessions::sse::Decoder::default(),
            synced: false,
        }
    }
}

#[cfg(feature = "sessions")]
impl Stream<'_> {
    /// Apply bounded complete SSE frames as they arrive. The callback receives
    /// the event, old checkpoint and proposed checkpoint for one transaction.
    ///
    /// # Errors
    /// Malformed events, duplicate barriers or storage failure end this stream.
    pub fn feed(
        &mut self,
        bytes: &[u8],
        mut publish: impl FnMut(&Value, &Journal, &Journal) -> bool,
    ) -> Result<(), Error> {
        use crate::sessions::Error as FrameError;
        self.decoder
            .feed(bytes, |frame| {
                if frame.kind == "effect/http-api/stream/failure" {
                    return Err(FrameError::Response);
                }
                let event = crate::document::parse_json_value(&frame.data, true)
                    .map_err(|_| FrameError::Response)?;
                let synced = self
                    .journal
                    .accept(&event, |old, next| publish(&event, old, next))
                    .map_err(|_| FrameError::Response)?;
                if synced && self.synced {
                    return Err(FrameError::Response);
                }
                self.synced |= synced;
                Ok(())
            })
            .map_err(|_| Error::Response)
    }

    #[must_use]
    pub fn synced(&self) -> bool {
        self.synced
    }

    /// Finish a finite log read. A partial read can resume from its checkpoint.
    ///
    /// # Errors
    /// Rejects truncation, prior failure or a missing sync barrier.
    pub fn finish(self) -> Result<(), Error> {
        self.decoder.finish().map_err(|_| Error::Response)?;
        if !self.synced {
            return Err(Error::Response);
        }
        Ok(())
    }
}
