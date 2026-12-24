//! Carry one structured result across interrupted turns and async answers.
//! The host supplies a complete question log, owns authorization and commits
//! the selected run and its inbox entry in the same workflow transaction.
use super::{
    Phase, Run, Source,
    context::{Context as Conversation, Filter, Prompt},
};
use crate::{
    Error, Result,
    dispatch::{
        Binding,
        queue::{
            Schedule,
            routing::{Context, Intent, Message, Route},
        },
        workflow::shared::Entries,
    },
    storage,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;

/// Recreate this handle from the original task run, even when waiting on
/// a later attempt. Never reuse a task/run identity within the same store.
pub struct Request {
    key: String,
    origin: Run,
}

/// The run to attach an approved answer to. Only the first replacement
/// needs a new output schema. A join never creates a second obligation.
pub enum Answer {
    Continue {
        previous: u64,
        run: u64,
        schema: Value,
    },
    Join {
        run: u64,
    },
}

impl Answer {
    /// Keep unrelated work intact. A queued join must stay addressed to
    /// its owner. Recheck that owner before later delivery.
    #[must_use]
    pub fn route(&self, schedule: &Schedule, context: Context, active: Option<u64>) -> Route {
        match self {
            Self::Continue { .. } => {
                let intent = if active.is_some() {
                    Intent::Queue
                } else {
                    Intent::Automatic
                };
                schedule.route(context, intent, Message::Command, false, false)
            }
            Self::Join { run } => {
                let route = schedule.route(
                    context,
                    Intent::Automatic,
                    Message::Prompt,
                    active == Some(*run),
                    false,
                );
                match route {
                    Route::Steer | Route::Unsupported => route,
                    _ => Route::Queue,
                }
            }
        }
    }
}

/// A named wait tracks the result separately from process exit. Use the
/// run projection for actual completion and outstanding background work.
pub enum Wait {
    Pending(u64),
    Reconcile(u64),
    Stopped(u64),
    Submitted { run: u64, value: Value },
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum State {
    Running,
    Interrupted,
    Stopped,
    Submitted(Value),
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Record {
    version: u32,
    schema: Value,
    owner: u64,
    previous: Option<u64>,
    state: State,
    /// Keep answered IDs to prevent replay after a second interruption.
    questions: BTreeMap<String, bool>,
}

fn stale() -> Error {
    Error::Conflict("Structured output request changed".into())
}

fn valid_id(value: &str) -> bool {
    !value.trim().is_empty() && value.len() <= 1024 && !value.chars().any(char::is_control)
}

impl Record {
    fn transfer(&mut self, successor: u64) -> Result<Answer> {
        if !matches!(self.state, State::Interrupted) || successor <= self.owner {
            return Err(stale());
        }
        let previous = std::mem::replace(&mut self.owner, successor);
        self.previous = Some(previous);
        self.state = State::Running;
        Ok(Answer::Continue {
            previous,
            run: successor,
            schema: self.schema.clone(),
        })
    }
}

impl Request {
    /// Scope a named result to one binding, task and original run.
    ///
    /// # Errors
    /// Refuses incomplete bindings, wakes and continuations as origins.
    pub fn new(binding: &Binding, origin: Run) -> Result<Self> {
        let Source::Task(task) = origin.source else {
            return Err(stale());
        };
        if !binding.complete() {
            return Err(stale());
        }
        let id = json!([
            binding.agent,
            binding.account,
            binding.workspace,
            binding.environment,
            task,
            origin.session,
            origin.ordinal
        ]);
        let digest = storage::hex(&Sha256::digest(id.to_string().as_bytes()));
        Ok(Self {
            key: format!("agent-kit/output/{digest}"),
            origin,
        })
    }

    /// Save the approved schema with the initial run. The host defines
    /// the schema dialect and validates it before registration.
    ///
    /// # Errors
    /// Rejects duplicate registrations, non-object schemas and failed writes.
    pub fn register(&self, db: &Entries<'_>, schema: &Value) -> Result<()> {
        if !schema.is_object() || db.get::<Value>(&self.key)?.is_some() {
            return Err(stale());
        }
        self.save(
            db,
            &Record {
                version: 1,
                schema: schema.clone(),
                owner: self.origin.ordinal,
                previous: None,
                state: State::Running,
                questions: BTreeMap::new(),
            },
        )
    }

    fn read(&self, db: &Entries<'_>) -> Result<Record> {
        let value = db.get::<Value>(&self.key)?.ok_or_else(stale)?;
        if value["version"] != 1 {
            return Err(Error::invalid("Use a compatible structured output reader"));
        }
        let record: Record = serde_json::from_value(value).map_err(|_| stale())?;
        let valid_owner = match record.previous {
            None => record.owner == self.origin.ordinal,
            Some(previous) => (self.origin.ordinal..record.owner).contains(&previous),
        };
        if !valid_owner
            || !record.schema.is_object()
            || record.questions.keys().any(|id| !valid_id(id))
        {
            return Err(stale());
        }
        Ok(record)
    }

    fn save(&self, db: &Entries<'_>, record: &Record) -> Result<()> {
        db.set(
            &self.key,
            &serde_json::to_value(record).map_err(|_| stale())?,
        )
    }

    /// Record a restart interruption with newly recovered question IDs.
    /// Prior open questions survive. Exclude permissions and secret prompts.
    ///
    /// # Errors
    /// Rejects stale owners, settled requests and duplicate questions.
    pub fn interrupt(&self, db: &Entries<'_>, cut: Run, questions: &[&str]) -> Result<()> {
        let mut record = self.read(db)?;
        if cut.phase != Phase::Interrupted
            || record.owner != cut.ordinal
            || cut.session != self.origin.session
            || cut.source
                != record
                    .previous
                    .map_or(self.origin.source, Source::Continuation)
            || !matches!(record.state, State::Running)
        {
            return Err(stale());
        }
        for &id in questions {
            if !valid_id(id) || record.questions.insert(id.to_owned(), true).is_some() {
                return Err(stale());
            }
        }
        record.state = State::Interrupted;
        self.save(db, &record)
    }

    /// Record an actual restart continuation before dispatch. A proposed
    /// restart alone must not prevent an answer from taking ownership.
    ///
    /// # Errors
    /// Rejects an unrelated successor, stale claim or discarded attempt.
    pub fn resume(&self, db: &Entries<'_>, successor: Run) -> Result<Answer> {
        let mut record = self.read(db)?;
        if successor.source != Source::Continuation(record.owner)
            || successor.session != self.origin.session
            || !matches!(successor.phase, Phase::Queued | Phase::Active)
        {
            return Err(stale());
        }
        let answer = record.transfer(successor.ordinal)?;
        self.save(db, &record)?;
        Ok(answer)
    }

    /// Consume a recovered question. Allocate the proposed ordinal only
    /// for a new continuation. On a join, discard that proposal and target
    /// the existing run. Commit the host's delivery intent before sending.
    ///
    /// # Errors
    /// Rejects missing or replayed questions, stale ordinals and closed work.
    pub fn answer(&self, db: &Entries<'_>, question: &str, proposed: u64) -> Result<Answer> {
        let mut record = self.read(db)?;
        let open = record.questions.get_mut(question).ok_or_else(stale)?;
        if !std::mem::take(open) {
            return Err(stale());
        }
        let answer = match record.state {
            State::Running => Answer::Join { run: record.owner },
            State::Interrupted => record.transfer(proposed)?,
            State::Stopped | State::Submitted(_) => return Err(stale()),
        };
        self.save(db, &record)?;
        Ok(answer)
    }

    /// Accept one structured value from its actual owner. Supply a local
    /// validator for the schema dialect. An error leaves the request open.
    ///
    /// # Errors
    /// Rejects wrong or stopped runs, duplicate submission, failed validation
    /// and storage failures.
    pub fn submit(
        &self,
        db: &Entries<'_>,
        run: u64,
        value: Value,
        validate: impl FnOnce(&Value, &Value) -> Result<()>,
    ) -> Result<()> {
        self.accept(db, run, None, value, validate)
    }

    /// Accept a result from the latest active turn for its own request
    /// or a still reachable, completed turn's outstanding contract. Build
    /// the conversation and provide user message metadata from the same
    /// authorized read as this transaction. Returns the result owner.
    ///
    /// # Errors
    /// Rejects stale or unrelated observations, superseded requests and
    /// all errors of [`Self::submit`].
    pub fn submit_from(
        &self,
        db: &Entries<'_>,
        conversation: &Conversation,
        caller: Run,
        prompts: impl FnOnce(&[Filter]) -> Result<Vec<Prompt>>,
        value: Value,
        validate: impl FnOnce(&Value, &Value) -> Result<()>,
    ) -> Result<Run> {
        let owner = conversation.recipient(caller, prompts)?;
        self.accept(db, owner.ordinal, Some(owner), value, validate)?;
        Ok(owner)
    }

    fn accept(
        &self,
        db: &Entries<'_>,
        run: u64,
        owner: Option<Run>,
        value: Value,
        validate: impl FnOnce(&Value, &Value) -> Result<()>,
    ) -> Result<()> {
        let mut record = self.read(db)?;
        if run != record.owner
            || !matches!(record.state, State::Running)
            || owner.is_some_and(|observed| {
                observed.session != self.origin.session
                    || observed.source
                        != record
                            .previous
                            .map_or(self.origin.source, Source::Continuation)
            })
        {
            return Err(stale());
        }
        validate(&record.schema, &value)?;
        record.state = State::Submitted(value);
        self.save(db, &record)
    }

    /// Close an abandoned request so late answers cannot revive it.
    ///
    /// # Errors
    /// Rejects a stale owner or already settled result.
    pub fn stop(&self, db: &Entries<'_>, run: u64) -> Result<()> {
        let mut record = self.read(db)?;
        if run != record.owner || matches!(record.state, State::Stopped | State::Submitted(_)) {
            return Err(stale());
        }
        record.state = State::Stopped;
        self.save(db, &record)
    }

    /// Re-read on a question, run, stop or output event and at the host's
    /// deadline. A timeout never changes the obligation.
    ///
    /// # Errors
    /// Rejects absent, unreadable or unsupported state.
    pub fn wait(&self, db: &Entries<'_>) -> Result<Wait> {
        let record = self.read(db)?;
        Ok(match record.state {
            State::Submitted(value) => Wait::Submitted {
                run: record.owner,
                value,
            },
            State::Stopped => Wait::Stopped(record.owner),
            State::Interrupted if !record.questions.values().any(|open| *open) => {
                Wait::Reconcile(record.owner)
            }
            State::Running | State::Interrupted => Wait::Pending(record.owner),
        })
    }

    /// Remove private state after all recipients have persisted the outcome.
    /// Do not reuse the original run identity.
    ///
    /// # Errors
    /// Refuses pending work, a different owner or already removed state.
    pub fn retire(&self, db: &Entries<'_>, run: u64) -> Result<()> {
        let record = self.read(db)?;
        if record.owner != run || !matches!(record.state, State::Stopped | State::Submitted(_)) {
            return Err(stale());
        }
        db.delete(&self.key)?;
        Ok(())
    }
}
