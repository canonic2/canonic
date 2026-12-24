//! One exclusive model picker on a private, idle Pi connection.
//! No prompt, account, provider, fallback or retry is selected implicitly.
pub use super::Progress;
use super::{Answer, Client, Event, busy, invalid};
use crate::relay::{Result, error};
use serde_json::{Value, json};

mod data;
pub use data::{Key, Menu, Model, State};

enum Change {
    Model(Key),
    Thinking(String),
}

enum Step {
    Initial,
    Catalog,
    Levels,
    Verify,
    Ready,
    Before(Change),
    Receipt(Change),
    ReadBack(Change),
    Failed,
}

pub struct Controls<'a> {
    client: &'a mut Client,
    step: Step,
    menu: Menu,
}

fn changed() -> crate::relay::Error {
    error(
        "pi_changed",
        "Pi session or effective selection changed. Refresh before continuing",
    )
}

impl<'a> Controls<'a> {
    /// Begin discovery with a state request. Provide the expected native
    /// session ID on resume. Hold the client until the last reply.
    ///
    /// # Errors
    /// Refuses pending work and invalid session identifiers.
    pub fn open(client: &'a mut Client, expected: Option<&str>) -> Result<(Self, Value)> {
        if !client.idle() {
            return Err(busy());
        }
        let menu = Menu::new(expected)?;
        let request = client.command("get_state", json!({}))?;
        Ok((
            Self {
                client,
                step: Step::Initial,
                menu,
            },
            request,
        ))
    }

    /// Only a verified, quiescent snapshot can drive a selection.
    #[must_use]
    pub fn menu(&self) -> Option<&Menu> {
        (matches!(self.step, Step::Ready) && self.client.idle()).then_some(&self.menu)
    }

    /// Select by provider and model ID together. Send the returned
    /// preflight first. Model changes can alter the available thinking levels.
    ///
    /// # Errors
    /// Rejects a busy client or a model outside the advertised catalog.
    pub fn select(&mut self, provider: &str, id: &str) -> Result<Value> {
        let key = self
            .menu()
            .ok_or_else(busy)?
            .models
            .iter()
            .find(|m| m.key.provider == provider && m.key.id == id)
            .ok_or_else(invalid)?
            .key
            .clone();
        self.begin(Change::Model(key))
    }

    /// # Errors
    /// Requires a selected model and an advertised thinking level.
    pub fn think(&mut self, level: &str) -> Result<Value> {
        let menu = self.menu().ok_or_else(busy)?;
        if menu.state.model.is_none() || !menu.levels.iter().any(|item| item == level) {
            return Err(invalid());
        }
        self.begin(Change::Thinking(level.into()))
    }

    fn begin(&mut self, change: Change) -> Result<Value> {
        let request = self.client.command("get_state", json!({}))?;
        self.step = Step::Before(change);
        Ok(request)
    }

    /// Answer an interleaved extension question with the original client.
    ///
    /// # Errors
    /// Returns the client's validation errors.
    pub fn answer(&mut self, key: u128, answer: Answer<'_>) -> Result<Value> {
        self.client.answer(key, answer)
    }

    /// Advance one record. A successful setter still requires a matching
    /// state read before the revised settings can be used.
    ///
    /// # Errors
    /// On a refusal, stale state, clamped level, bad frame or unexpected work,
    /// discard the picker. Reconcile with the provider before retrying.
    pub fn receive(&mut self, record: Value) -> Result<Progress> {
        let step = std::mem::replace(&mut self.step, Step::Failed);
        if matches!(step, Step::Failed) {
            return Err(invalid());
        }
        match self.client.control_event(record)? {
            Event::Response(reply) => self.advance(step, &reply["data"]),
            other => {
                self.step = step;
                Ok(Progress::Other(other))
            }
        }
    }

    fn send(&mut self, step: Step, command: &str, fields: Value) -> Result<Progress> {
        let request = self.client.command(command, fields)?;
        self.step = step;
        Ok(Progress::Send(request))
    }

    fn advance(&mut self, step: Step, data: &Value) -> Result<Progress> {
        match step {
            Step::Initial => {
                self.menu.state = self.menu.observe(data)?;
                self.send(Step::Catalog, "get_available_models", json!({}))
            }
            Step::Catalog => {
                self.menu.models = data::catalog(data)?;
                self.send(Step::Levels, "get_available_thinking_levels", json!({}))
            }
            Step::Levels => {
                self.menu.levels = data::levels(data)?;
                self.send(Step::Verify, "get_state", json!({}))
            }
            Step::Verify => {
                self.menu.verify(data)?;
                self.step = Step::Ready;
                Ok(Progress::Ready)
            }
            Step::Before(change) => {
                self.menu.verify(data)?;
                let (method, fields) = match &change {
                    Change::Model(key) => (
                        "set_model",
                        json!({"provider":key.provider,"modelId":key.id}),
                    ),
                    Change::Thinking(level) => ("set_thinking_level", json!({"level":level})),
                };
                self.send(Step::Receipt(change), method, fields)
            }
            Step::Receipt(change) => {
                if let Change::Model(key) = &change
                    && &data::key(data)? != key
                {
                    return Err(changed());
                }
                self.send(Step::ReadBack(change), "get_state", json!({}))
            }
            Step::ReadBack(change) => {
                let state = self.menu.observe(data)?;
                match change {
                    Change::Model(key) if state.model.as_ref() == Some(&key) => {
                        self.menu.state = state;
                        self.send(Step::Levels, "get_available_thinking_levels", json!({}))
                    }
                    Change::Thinking(level)
                        if state.model == self.menu.state.model && state.thinking == level =>
                    {
                        self.menu.state = state;
                        self.step = Step::Ready;
                        Ok(Progress::Ready)
                    }
                    _ => Err(changed()),
                }
            }
            Step::Ready | Step::Failed => Err(invalid()),
        }
    }
}
