//! Read the currently selected native branch without changing the session.
pub mod checkpoints;
use super::{Answer, Client, Event, Progress, busy, invalid};
use crate::{
    dispatch::history::{self, Limits, LivePi, Transcript},
    relay::{Result, error},
};
use serde_json::{Value, json};
use std::sync::Arc;

/// One private, in-memory log for an authorized Pi child and session.
/// Discard it if the session file is replaced or the provider rewrites history.
pub struct Log {
    origin: Arc<()>,
    entries: LivePi,
    file: Option<String>,
}

impl Log {
    pub(super) fn listing(
        client: &Client,
        identity: &super::sessions::Identity,
        limits: Limits,
        data: &Value,
    ) -> Result<Self> {
        let mut log = Self::new(client, &identity.session, limits).map_err(|_| invalid())?;
        log.entries
            .append(data)
            .map_err(|cause| error("pi_history", &cause.to_string()))?;
        log.file.clone_from(&identity.file);
        Ok(log)
    }

    /// # Errors
    /// Refuses a missing session ID or inconsistent bounds.
    pub fn new(
        client: &Client,
        session: &str,
        limits: Limits,
    ) -> std::result::Result<Self, history::Error> {
        Ok(Self {
            origin: Arc::clone(&client.origin),
            entries: LivePi::new(session, limits)?,
            file: None,
        })
    }

    /// The last verified active entry, including non-message entries.
    /// Recheck this selection before cloning a live conversation.
    #[must_use]
    pub fn leaf(&self) -> Option<&str> {
        self.entries.leaf()
    }

    /// Return the last verified branch as portable, reviewable text.
    ///
    /// # Errors
    /// Returns an empty-history error for branches without a visible user prompt.
    pub fn transcript(&self) -> std::result::Result<Transcript, history::Error> {
        self.entries.transcript()
    }

    /// Request a session check, then all entries since the last committed
    /// append. Keep driving the refresh through the final identity check.
    ///
    /// # Errors
    /// Rejects another connection or outstanding work.
    pub fn refresh<'a>(&'a mut self, client: &'a mut Client) -> Result<(Refresh<'a>, Value)> {
        if !Arc::ptr_eq(&self.origin, &client.origin) {
            return Err(invalid());
        }
        if !client.idle() {
            return Err(busy());
        }
        let first = client.command("get_state", json!({}))?;
        Ok((
            Refresh {
                client,
                log: self,
                step: Step::Before,
                pending_file: None,
            },
            first,
        ))
    }
}

enum Step {
    Before,
    Read,
    After(Value),
    Closed,
}

pub struct Refresh<'a> {
    client: &'a mut Client,
    log: &'a mut Log,
    step: Step,
    pending_file: Option<String>,
}

impl Refresh<'_> {
    /// # Errors
    /// Returns the client's validation errors for a pending extension question.
    pub fn answer(&mut self, key: u128, answer: Answer<'_>) -> Result<Value> {
        self.client.answer(key, answer)
    }

    /// Route each response in order. Only `Ready` commits new entries.
    /// An error closes the refresh and preserves the prior branch.
    ///
    /// # Errors
    /// Rejects changed or active sessions, invalid records and excessive history.
    pub fn receive(&mut self, record: Value) -> Result<Progress> {
        let step = std::mem::replace(&mut self.step, Step::Closed);
        if matches!(step, Step::Closed) {
            return Err(invalid());
        }
        let mut reply = match self.client.control_event(record)? {
            Event::Response(reply) => reply,
            other => {
                self.step = step;
                return Ok(Progress::Other(other));
            }
        };
        match step {
            Step::Before => {
                self.verify(&reply["data"])?;
                let fields = match self.log.entries.cursor() {
                    Some(cursor) => json!({"since":cursor}),
                    None => json!({}),
                };
                let read = self.client.command("get_entries", fields)?;
                self.step = Step::Read;
                Ok(Progress::Send(read))
            }
            Step::Read => {
                let check = self.client.command("get_state", json!({}))?;
                self.step = Step::After(reply["data"].take());
                Ok(Progress::Send(check))
            }
            Step::After(data) => {
                self.verify(&reply["data"])?;
                self.log
                    .entries
                    .append(&data)
                    .map_err(|cause| error("pi_history", &cause.to_string()))?;
                if self.log.file.is_none() {
                    self.log.file = self.pending_file.take();
                }
                Ok(Progress::Ready)
            }
            Step::Closed => Err(invalid()),
        }
    }

    fn verify(&mut self, state: &Value) -> Result<()> {
        if state["sessionId"] != self.log.entries.session() {
            return Err(error("pi_changed", "Pi history belongs to another session"));
        }
        super::check_idle(state)?;
        // Keep the path opaque. An empty marker denotes an in-memory session.
        let file = match state.get("sessionFile") {
            None => "",
            Some(Value::String(path)) if !path.is_empty() && path.len() <= 4096 => path,
            _ => return Err(invalid()),
        };
        if let Some(previous) = self.log.file.as_deref().or(self.pending_file.as_deref()) {
            if previous != file {
                return Err(error("pi_changed", "Pi session file changed"));
            }
        } else {
            self.pending_file = Some(file.to_owned());
        }
        Ok(())
    }
}
