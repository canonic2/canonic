//! Guarded rollback of one persisted Pi session on an ordered RPC stream.
use super::{
    Action, Answer, Choice, Client, Event, Identity, Outcome, Progress, Transition, changed,
    invalid,
};
use crate::{
    dispatch::history::Limits,
    pi::history::{Log, checkpoints::Cut},
    relay::Result,
};
use serde_json::{Value, json};

enum Step {
    Check,
    Read,
    Change,
    Inspect,
    Confirm,
    Ready,
    Closed,
}

/// A fork before a reviewed user entry. Read every frame in order on
/// the same connection, including notifications and extension requests.
/// Never resume a failed operation by replaying its last command.
pub struct Rollback<'a> {
    change: Transition<'a>,
    cut: &'a Cut<'a>,
    limits: Limits,
    step: Step,
    log: Option<Log>,
    uncertain: bool,
}

impl<'a> Rollback<'a> {
    /// Begin on the client that loaded the reviewed cut. Only a persisted
    /// source and an explicit first discarded user entry are eligible.
    /// Send the returned state request before consuming its response.
    ///
    /// # Errors
    /// Refuses an idle-state conflict, another client, an incomplete
    /// checkpoint or a mismatched fork menu.
    pub fn begin(
        client: &'a mut Client,
        cut: &'a Cut<'a>,
        menu: &[Choice],
        limits: Limits,
    ) -> Result<(Self, Value)> {
        let source = cut.source(client)?;
        let choice = cut.choice(menu)?.ok_or_else(invalid)?;
        let (change, first) = Transition::begin(client, source, Action::Fork(choice))?;
        Ok((
            Self {
                change,
                cut,
                limits,
                step: Step::Check,
                log: None,
                uncertain: false,
            },
            first,
        ))
    }

    /// True after releasing a fork command. Keep the original journal
    /// until the final ownership check in [`Self::finish`] succeeds.
    #[must_use]
    pub fn uncertain(&self) -> bool {
        self.uncertain
    }

    /// # Errors
    /// Rejects invalid or stale extension responses and closed operations.
    pub fn answer(&mut self, key: u128, answer: Answer<'_>) -> Result<Value> {
        if matches!(self.step, Step::Ready | Step::Closed) {
            return Err(invalid());
        }
        self.change.answer(key, answer)
    }

    fn effective(&self) -> Result<&Identity> {
        match self.change.outcome.as_ref().ok_or_else(invalid)? {
            Outcome::Cancelled => Ok(&self.change.source),
            Outcome::Changed { identity, .. } if identity.file.is_some() => Ok(identity),
            Outcome::Changed { .. } => Err(changed()),
        }
    }

    /// Feed every frame on the private stream in order. Process each
    /// returned event before reading more. Send each returned command once.
    ///
    /// # Errors
    /// A conflicting wake, lost ownership, protocol error or unexpected
    /// ancestry closes the operation. Discard the connection and reconcile
    /// the native file before any retry after an uncertain change.
    pub fn receive(&mut self, record: Value) -> Result<Progress> {
        let step = std::mem::replace(&mut self.step, Step::Closed);
        if matches!(step, Step::Ready | Step::Closed) {
            return Err(invalid());
        }
        if matches!(step, Step::Change) {
            let event = self.change.receive(record)?;
            self.uncertain |= self.change.uncertain();
            if matches!(event, Progress::Ready) {
                self.effective()?;
                return self.send(Step::Inspect, "get_entries");
            }
            if let Progress::Other(ref other) = event {
                quiet(other)?;
            }
            self.step = step;
            return Ok(event);
        }
        let data = match self.change.client.control_event(record)? {
            Event::Response(mut reply) => reply["data"].take(),
            event => {
                quiet(&event)?;
                self.step = step;
                return Ok(Progress::Other(event));
            }
        };
        match step {
            Step::Check => {
                self.change.source.verify(&data)?;
                self.send(Step::Read, "get_entries")
            }
            Step::Read => {
                let source =
                    Log::listing(self.change.client, &self.change.source, self.limits, &data)?;
                if !self.cut.unchanged(&source) {
                    return Err(changed());
                }
                // A fresh state read also starts the ordinary fork transition.
                self.send(Step::Change, "get_state")
            }
            Step::Inspect => {
                let log = Log::listing(self.change.client, self.effective()?, self.limits, &data)?;
                let matches = match self.change.outcome {
                    Some(Outcome::Cancelled) => self.cut.unchanged(&log),
                    Some(Outcome::Changed { .. }) => self.cut.matches(&log.branch(|_| None)?),
                    None => false,
                };
                if !matches {
                    return Err(changed());
                }
                self.log = Some(log);
                self.send(Step::Confirm, "get_state")
            }
            Step::Confirm => {
                self.effective()?.verify(&data)?;
                self.step = Step::Ready;
                Ok(Progress::Ready)
            }
            Step::Change | Step::Closed | Step::Ready => Err(invalid()),
        }
    }

    fn send(&mut self, step: Step, command: &str) -> Result<Progress> {
        let frame = self.change.client.command(command, json!({}))?;
        self.step = step;
        Ok(Progress::Send(frame))
    }

    /// After draining prior events, recheck the active host operation,
    /// stop requests and authorization for the effective file. Keep host
    /// ownership serialized through the commit of the returned log.
    ///
    /// # Errors
    /// Refuses incomplete verification and lost or revoked ownership.
    pub fn finish(self, owns: impl FnOnce(&Identity, &Identity) -> bool) -> Result<(Outcome, Log)> {
        if !matches!(self.step, Step::Ready) || !owns(&self.change.source, self.effective()?) {
            return Err(changed());
        }
        Ok((self.change.finish()?, self.log.ok_or_else(invalid)?))
    }
}

fn quiet(event: &Event) -> Result<()> {
    match event {
        Event::Settled { .. } => Err(changed()),
        Event::Notification(frame)
            if matches!(
                frame["type"].as_str(),
                Some(
                    "turn_start"
                        | "message_start"
                        | "tool_execution_start"
                        | "turn_end"
                        | "agent_end"
                        | "auto_retry_end"
                        | "auto_compaction_end"
                )
            ) =>
        {
            Err(changed())
        }
        _ => Ok(()),
    }
}
