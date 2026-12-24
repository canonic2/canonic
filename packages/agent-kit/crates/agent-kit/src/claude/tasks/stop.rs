//! Correlate an explicit stop with its live task on one native stream.
use super::{Location, Report, Task, Tracker, invalid, response};
use crate::relay::Result;
use serde_json::{Value, json};

/// A successful control response is not a terminal task notification.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Stop {
    Pending(String),
    Accepted,
}

#[derive(Debug, Eq, PartialEq)]
pub enum StopReply<'a> {
    Accepted(&'a str),
    Rejected(&'a str),
}

impl Task {
    /// A task visible only in a restored list may belong to a previous process.
    #[must_use]
    pub fn can_request_stop(&self) -> bool {
        self.started
            && self.location != Location::Missing
            && self.outcome.is_none()
            && self.stop.is_none()
    }

    #[must_use]
    pub fn stop(&self) -> Option<&Stop> {
        self.stop.as_deref()
    }

    fn awaiting(&self, id: &str) -> bool {
        matches!(self.stop(), Some(Stop::Pending(request)) if request == id)
    }

    fn acknowledge(&mut self, accepted: bool) -> StopReply<'_> {
        if accepted {
            self.stop = Some(Stop::Accepted.into());
            StopReply::Accepted(&self.id)
        } else {
            self.stop = None;
            StopReply::Rejected(&self.id)
        }
    }
}

impl Report<'_> {
    /// Correlate a reply that arrived after this task's notification,
    /// even if its native ID has since been reused on the stream.
    ///
    /// # Errors
    /// Rejects malformed, duplicate or unrelated replies.
    pub fn stop_reply(&mut self, frame: &Value) -> Result<StopReply<'_>> {
        let (id, accepted) = response(frame)?;
        if !self.task.awaiting(id) {
            return Err(invalid());
        }
        Ok(self.task.acknowledge(accepted))
    }
}

impl Tracker {
    /// After checking permissions, send this private control request once
    /// on the same stream, reserving the `agent-kit.stop.` request prefix.
    /// A timeout leaves the stop pending until independently reconciled.
    ///
    /// # Errors
    /// Rejects stale or foreign observations, snapshot-only, missing and
    /// terminal tasks and duplicate requests.
    pub fn request_stop(&mut self, observed: &Task) -> Result<Value> {
        let task = self.current(observed)?;
        if !task.can_request_stop() {
            return Err(invalid());
        }
        let mut nonce = [0; 16];
        getrandom::fill(&mut nonce).map_err(|_| invalid())?;
        let request = format!("agent-kit.stop.{:032x}", u128::from_le_bytes(nonce));
        let frame = json!({"type":"control_request","request_id":request,
            "request":{"subtype":"stop_task","task_id":task.id}});
        task.stop = Some(Stop::Pending(request).into());
        Ok(frame)
    }

    /// Route this stream's stop responses here. Only a definite rejection
    /// permits another request. No response retires a task or sets its outcome.
    ///
    /// # Errors
    /// Rejects malformed or unrelated responses, including late replies
    /// after the original task was retired or finished.
    pub fn stop_reply(&mut self, frame: &Value) -> Result<StopReply<'_>> {
        let (id, accepted) = response(frame)?;
        let task = self
            .tasks
            .values_mut()
            .find(|t| t.awaiting(id))
            .ok_or_else(invalid)?;
        Ok(task.acknowledge(accepted))
    }
}
