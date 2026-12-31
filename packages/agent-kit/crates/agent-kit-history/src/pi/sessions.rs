//! Native Pi session replacement on one private RPC client. Keep the
//! original history until the provider confirms the replacement.
use super::{Answer, Client, Event, Progress, busy, invalid};
use crate::{
    dispatch::Draft,
    relay::{Result, error},
};
use serde_json::{Value, json};
#[cfg(feature = "sessions")]
pub mod copy;
mod rollback;
pub use rollback::Rollback;
mod targets;
pub use targets::{Action, Choice, Identity, choices};

fn changed() -> crate::relay::Error {
    error(
        "pi_changed",
        "Pi session or branch changed. Reconcile before continuing",
    )
}

pub enum Outcome {
    Cancelled,
    Changed {
        identity: Identity,
        /// A fork can return text for review. It is never submitted.
        draft: Option<Draft>,
    },
}

enum Step {
    Before,
    Validate,
    Sent,
    Verify { cancelled: bool },
    Closed,
}

pub struct Transition<'a> {
    client: &'a mut Client,
    source: Identity,
    action: Action,
    step: Step,
    uncertain: bool,
    outcome: Option<Outcome>,
}

impl<'a> Transition<'a> {
    /// Begin a single authorized operation. Send the returned state check.
    /// Before resuming, authorize both the session file and the workspace
    /// it names. Native extensions may run on a session change.
    ///
    /// # Errors
    /// Refuses pending work and invalid destinations.
    pub fn begin(
        client: &'a mut Client,
        source: Identity,
        action: Action,
    ) -> Result<(Self, Value)> {
        if !client.idle() {
            return Err(busy());
        }
        source.check()?;
        action.validate(&source)?;
        let first = client.command("get_state", json!({}))?;
        Ok((
            Self {
                client,
                source,
                action,
                step: Step::Before,
                uncertain: false,
                outcome: None,
            },
            first,
        ))
    }

    /// True from the moment a mutation is offered for writing through
    /// confirmation. On transport loss do not repeat it automatically.
    #[must_use]
    pub fn uncertain(&self) -> bool {
        self.uncertain
    }

    /// Consume the transition to retrieve the confirmed outcome.
    ///
    /// # Errors
    /// Rejects attempts to finish before the identity check.
    pub fn finish(self) -> Result<Outcome> {
        self.outcome.ok_or_else(invalid)
    }

    /// # Errors
    /// Returns the client's validation errors for a pending extension question.
    pub fn answer(&mut self, key: u128, answer: Answer<'_>) -> Result<Value> {
        self.client.answer(key, answer)
    }

    /// Drive each returned command once. A cancellation also needs a
    /// readback of the original session before it can be trusted.
    ///
    /// # Errors
    /// A mismatch or refusal closes this transition. Reconcile uncertain
    /// changes on the original account before deciding how to recover.
    pub fn receive(&mut self, record: Value) -> Result<Progress> {
        let step = std::mem::replace(&mut self.step, Step::Closed);
        if matches!(step, Step::Closed) {
            return Err(invalid());
        }
        let data = match self.client.control_event(record)? {
            Event::Response(mut reply) => reply["data"].take(),
            other => {
                self.step = step;
                return Ok(Progress::Other(other));
            }
        };
        match step {
            Step::Before => {
                self.source.verify(&data)?;
                let request = match &self.action {
                    Action::Fork(_) => self.client.command("get_fork_messages", json!({}))?,
                    Action::Clone { leaf } => {
                        self.client.command("get_entries", json!({"since":leaf}))?
                    }
                    Action::Fresh | Action::Resume(_) => return self.submit(),
                };
                self.step = Step::Validate;
                Ok(Progress::Send(request))
            }
            Step::Validate => {
                self.action.verify(&data)?;
                self.submit()
            }
            Step::Sent => {
                let cancelled = data["cancelled"].as_bool().ok_or_else(invalid)?;
                if !cancelled
                    && let Action::Fork(choice) = &self.action
                    && data["text"] != choice.text
                {
                    return Err(changed());
                }
                let check = self.client.command("get_state", json!({}))?;
                self.step = Step::Verify { cancelled };
                Ok(Progress::Send(check))
            }
            Step::Verify { cancelled } => {
                let effective = Identity::read(&data)?;
                self.outcome = Some(self.confirm(effective, cancelled)?);
                self.uncertain = false;
                Ok(Progress::Ready)
            }
            Step::Closed => Err(invalid()),
        }
    }

    fn submit(&mut self) -> Result<Progress> {
        let (command, fields) = match &self.action {
            Action::Fresh => ("new_session", json!({})),
            Action::Resume(target) => ("switch_session", json!({"sessionPath":target.file})),
            Action::Fork(choice) => ("fork", json!({"entryId":choice.entry})),
            Action::Clone { .. } => ("clone", json!({})),
        };
        let request = self.client.command(command, fields)?;
        self.step = Step::Sent;
        self.uncertain = true;
        Ok(Progress::Send(request))
    }

    fn confirm(&self, effective: Identity, cancelled: bool) -> Result<Outcome> {
        if cancelled {
            return if effective == self.source {
                Ok(Outcome::Cancelled)
            } else {
                Err(changed())
            };
        }
        if effective.session == self.source.session
            || (effective.file.is_some() && effective.file == self.source.file)
        {
            return Err(changed());
        }
        let draft = match &self.action {
            Action::Resume(target) if *target != effective => return Err(changed()),
            Action::Fork(choice) => Some(Draft {
                text: choice.text.clone(),
                attachments: Vec::new(),
            }),
            _ => None,
        };
        Ok(Outcome::Changed {
            identity: effective,
            draft,
        })
    }
}
