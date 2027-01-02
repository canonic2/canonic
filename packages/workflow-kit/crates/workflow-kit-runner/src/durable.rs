//! Durable execution of a pinned plan in deterministic dispatch order.
//! Hosts authenticate triggers and protect the private run store.
pub use canonic_agent_kit_dispatch::dispatch::workflow as ledger;

use super::schedule::{Cron, Minute};
use canonic_workflow_kit_engine::{
    Action, Completion, Dispatch, Event, FailureKind, Trigger, Value, Workflow,
};
use canonic_workflow_kit_engine::{Capability, Run as Engine};
use ledger::{Definition, Kind, Outcome, Run, Status, Step, Store};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::BTreeSet;

const LIMIT: usize = 15 * 1024 * 1024;
const RESERVED: &str = "_steps/";

/// The revision pins all source files, imports, grants, account scope and
/// engine version. Never edit a revision in place.
pub struct Admission<'a> {
    pub name: &'a str,
    pub revision: &'a str,
    pub plan: &'a Workflow,
    pub grants: &'a BTreeSet<Capability>,
}

/// A trusted event ID or a calendar minute resolved by the host.
#[derive(Clone, Copy)]
pub enum Source<'a> {
    Manual(&'a str),
    Schedule { spec: &'a str, minute: Minute },
    Event { source: &'a str, id: &'a str },
    Webhook { name: &'a str, id: &'a str },
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("invalid workflow admission")]
    Admission,
    #[error("receipt or claim mismatch")]
    Conflict,
    #[error("reconcile the pending operation before continuing")]
    Reconcile,
    #[error("workflow storage failure")]
    Storage(#[from] canonic_agent_kit_files::Error),
}

/// Execute only newly claimed work. A pending operation without a receipt
/// requires a downstream lookup, even after a worker restart.
pub enum Next {
    Effect {
        claim: Run,
        request: Box<Dispatch>,
        timeout_ms: u64,
    },
    Approval {
        pending: Run,
        prompt: String,
    },
    Sleep {
        until_ms: u64,
    },
    Reconcile(Run),
    End(Run),
}

impl<'a> Admission<'a> {
    fn definition(&self) -> Definition {
        Definition {
            name: self.name.into(),
            version: self.revision.into(),
            steps: vec![Step {
                name: "workflow".into(),
                kind: Kind::Code,
                arguments: Value::Null,
            }],
        }
    }

    fn start(&self, input: &Value) -> Result<Engine<'a>, Error> {
        if self.name.starts_with(RESERVED) || encoded_size(input) > LIMIT {
            return Err(Error::Admission);
        }
        let args = input.as_object().ok_or(Error::Admission)?.clone();
        self.plan
            .start(args, self.grants)
            .map_err(|_| Error::Admission)
    }

    /// Validate a trigger and its inputs before reserving a delivery key.
    /// Authenticate the source first. Retries keep the original definition.
    ///
    /// # Errors
    /// Refuse undeclared sources, off-schedule ticks and invalid grants.
    pub fn deliver(
        &self,
        store: &Store,
        source: Source<'_>,
        input: Value,
        now: u64,
    ) -> Result<Run, Error> {
        self.start(&input)?;
        let declared = |t| self.plan.triggers().contains(&t);
        let (trigger, key) = match source {
            Source::Manual(id) if !id.trim().is_empty() => {
                (ledger::Trigger::Manual, format!("manual/{id}"))
            }
            Source::Schedule { spec, minute }
                if minute.due_ms <= now
                    && declared(Trigger::Schedule(spec.into()))
                    && spec.parse::<Cron>().is_ok_and(|cron| cron.matches(minute)) =>
            {
                let due_ms = minute.due_ms;
                (
                    ledger::Trigger::Scheduled { due_ms },
                    format!("schedule/{}/{spec}/{due_ms}", spec.len()),
                )
            }
            Source::Event { source, id }
                if !id.trim().is_empty() && declared(Trigger::Event(source.into())) =>
            {
                (
                    ledger::Trigger::Event {
                        source: source.into(),
                    },
                    format!("event/{}/{source}/{id}", source.len()),
                )
            }
            Source::Webhook { name, id }
                if !id.trim().is_empty() && declared(Trigger::Webhook(name.into())) =>
            {
                (
                    ledger::Trigger::Webhook,
                    format!("webhook/{}/{name}/{id}", name.len()),
                )
            }
            _ => return Err(Error::Admission),
        };
        Ok(store.start_or_resume(self.definition(), &key, trigger, input, now)?)
    }

    /// Visit only resumable parent deliveries pinned to this definition.
    /// Retain the entire private store for the configured deduplication window.
    ///
    /// # Errors
    /// Propagates store read and validation errors.
    pub fn pending(&self, store: &Store, mut visit: impl FnMut(Run)) -> Result<(), Error> {
        let definition = self.definition();
        store.pending(|run| {
            if matches!(run.status(), Status::Running | Status::Ready)
                && run.definition() == &definition
            {
                visit(run);
            }
            Ok(())
        })?;
        Ok(())
    }

    /// Reopen a delivery from this store. Hold the host's worker lease for
    /// the session. Only a recovery worker may reconcile an abandoned claim.
    ///
    /// # Errors
    /// Reject a different store, revision or grant set.
    pub fn resume<'b>(&self, store: &'b Store, delivery: &Run) -> Result<Session<'b>, Error>
    where
        'a: 'b,
    {
        if delivery.definition() != &self.definition() {
            return Err(Error::Admission);
        }
        let current = store.load(self.name, delivery.key())?;
        if current.id() != delivery.id() || current.definition() != delivery.definition() {
            return Err(Error::Conflict);
        }
        let engine = self.start(current.input())?;
        let parent = if current.status() == &Status::Ready {
            store.claim(&current)?
        } else {
            current
        };
        Ok(Session {
            journal: Journal { store, parent },
            engine,
            clock: 0,
            pending: None,
        })
    }
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Receipt {
    Result(Value),
    Retry(bool),
}

impl Receipt {
    fn outcome(self) -> Result<Outcome, Error> {
        let encoded = serde_json::to_value(self).map_err(|_| Error::Conflict)?;
        // Reserve space for the run envelope. A known, unrecordable success
        // is terminal. It must never leave the host tempted to retry a write.
        Ok(if encoded_size(&encoded) > LIMIT {
            Outcome::Failed
        } else {
            Outcome::Complete(encoded)
        })
    }
}

fn encoded_size(value: &Value) -> usize {
    serde_json::to_vec(value).map_or(LIMIT + 1, |bytes| bytes.len())
}

/// Record a known result. Never retry a lost reply. Large results should be
/// stored as private artifacts and referenced by identifier (15 MiB limit).
///
/// # Errors
/// Reject stale and foreign claims, approval receipts and uncertain outcomes.
pub fn settle(store: &Store, claim: &Run, receipt: Completion, now: u64) -> Result<Run, Error> {
    if !claim.definition().name.starts_with(RESERVED) {
        return Err(Error::Conflict);
    }
    let outcome = match receipt {
        Completion::Success(value) => Receipt::Result(value).outcome()?,
        Completion::Failure(FailureKind::Transient, _) => Receipt::Retry(true).outcome()?,
        Completion::Failure(FailureKind::Failed, _) => Receipt::Retry(false).outcome()?,
        Completion::Failure(
            FailureKind::Unknown | FailureKind::TimedOut | FailureKind::Cancelled,
            _,
        ) => return Err(Error::Reconcile),
        Completion::Failure(_, _) => Outcome::Failed,
        Completion::Approved => return Err(Error::Conflict),
    };
    Ok(store.finish(claim, outcome, now)?)
}

fn completed(child: &Run, approval: bool) -> Result<Completion, Error> {
    let value = child.outputs().first().ok_or(Error::Conflict)?;
    if approval {
        return if value == true {
            Ok(Completion::Approved)
        } else {
            Err(Error::Conflict)
        };
    }
    match serde_json::from_value(value.clone()).map_err(|_| Error::Conflict)? {
        Receipt::Result(value) => Ok(Completion::Success(value)),
        Receipt::Retry(retry) => Ok(Completion::Failure(
            if retry {
                FailureKind::Transient
            } else {
                FailureKind::Failed
            },
            "Workflow operation failed".into(),
        )),
    }
}

struct Journal<'a> {
    store: &'a Store,
    parent: Run,
}

impl Journal<'_> {
    fn ended(&self) -> Result<Option<Next>, Error> {
        let current = self
            .store
            .load(&self.parent.definition().name, self.parent.key())?;
        if current.status() != &Status::Running {
            return Ok(Some(Next::End(current)));
        }
        if self.parent != current {
            return Err(Error::Conflict);
        }
        Ok(None)
    }

    fn name(&self) -> String {
        format!("{RESERVED}{}", self.parent.id())
    }

    fn entry(&self, key: &str, kind: Kind, args: Value, now: u64) -> Result<Run, Error> {
        let def = Definition {
            name: self.name(),
            version: self.parent.definition().version.clone(),
            steps: vec![Step {
                name: "effect".into(),
                kind,
                arguments: args,
            }],
        };
        Ok(self
            .store
            .start(def, key, ledger::Trigger::Manual, Value::Null, now)?)
    }

    fn timer(&self, clock: u64, until: u64, now: u64) -> Result<Option<Next>, Error> {
        let timer = self.entry(
            &format!("timer-{until}"),
            Kind::Delay(until.checked_sub(clock).ok_or(Error::Conflict)?),
            Value::Null,
            now,
        )?;
        match timer.status() {
            Status::Sleeping { until_ms } if *until_ms > now => Ok(Some(Next::Sleep {
                until_ms: *until_ms,
            })),
            Status::Sleeping { .. } => {
                self.store.wake(&timer, now)?;
                Ok(None)
            }
            Status::Completed => Ok(None),
            Status::Cancelled => self.end(Outcome::Failed, now).map(Some),
            _ => Err(Error::Conflict),
        }
    }
    fn end(&self, outcome: Outcome, now: u64) -> Result<Next, Error> {
        Ok(Next::End(self.store.finish(&self.parent, outcome, now)?))
    }
}

struct Pending {
    ticket: u64,
    prompt: Option<String>,
}

/// The live engine replays each settled receipt once at recovery. Subsequent
/// calls read only outstanding work. This mode serializes parallel effects.
pub struct Session<'a> {
    journal: Journal<'a>,
    engine: Engine<'a>,
    clock: u64,
    pending: Option<Pending>,
}

impl Session<'_> {
    fn receipt(&mut self, child: Run, now: u64) -> Result<Option<Next>, Error> {
        let pending = self.pending.as_ref().ok_or(Error::Conflict)?;
        match child.status() {
            Status::Waiting => Ok(Some(Next::Approval {
                pending: child,
                prompt: pending.prompt.clone().ok_or(Error::Conflict)?,
            })),
            Status::Running => Ok(Some(Next::Reconcile(child))),
            Status::Completed => {
                self.engine
                    .complete(
                        pending.ticket,
                        self.clock,
                        completed(&child, pending.prompt.is_some())?,
                    )
                    .map_err(|_| Error::Conflict)?;
                self.pending = None;
                Ok(None)
            }
            Status::Failed | Status::Cancelled => self.journal.end(Outcome::Failed, now).map(Some),
            _ => Err(Error::Conflict),
        }
    }

    fn dispatch(&mut self, request: Dispatch, now: u64) -> Result<Option<Next>, Error> {
        let (kind, prompt) = match &request.action {
            Action::Approve(text) => (Kind::Approval, Some(text.clone())),
            _ => (Kind::Code, None),
        };
        let child = self.journal.entry(
            &request.ticket.to_string(),
            kind,
            json!({"step":request.step,"attempt":request.attempt}),
            now,
        )?;
        self.pending = Some(Pending {
            ticket: request.ticket,
            prompt,
        });
        if child.status() == &Status::Ready {
            let timeout_ms = request
                .deadline_ms
                .ok_or(Error::Conflict)?
                .saturating_sub(self.clock);
            if let Some(end) = self.journal.ended()? {
                return Ok(Some(end));
            }
            let claim = self.journal.store.claim(&child)?;
            return Ok(Some(Next::Effect {
                claim,
                request: Box::new(request),
                timeout_ms,
            }));
        }
        self.receipt(child, now)
    }

    /// Continue after settlement, an authenticated signal or a timer. Stop
    /// using this session after an error or terminal outcome.
    ///
    /// # Errors
    /// Refuse inconsistent records, failed storage and stale transitions.
    pub fn advance(
        &mut self,
        now: u64,
        summarize: impl FnOnce(&Value) -> Value,
    ) -> Result<Next, Error> {
        if let Some(end) = self.journal.ended()? {
            return Ok(end);
        }
        if let Some(pending) = &self.pending {
            let child = self
                .journal
                .store
                .load(&self.journal.name(), &pending.ticket.to_string())?;
            if let Some(next) = self.receipt(child, now)? {
                return Ok(next);
            }
        }
        loop {
            match self.engine.poll(self.clock).map_err(|_| Error::Conflict)? {
                Event::Failed(_) => return self.journal.end(Outcome::Failed, now),
                Event::Complete(output) => {
                    let value = summarize(&output);
                    let outcome = if encoded_size(&value)
                        .saturating_add(encoded_size(self.journal.parent.input()))
                        > LIMIT
                    {
                        Outcome::Failed
                    } else {
                        Outcome::Complete(value)
                    };
                    return self.journal.end(outcome, now);
                }
                Event::Waiting {
                    until_ms: Some(until),
                } => {
                    if let Some(wait) = self.journal.timer(self.clock, until, now)? {
                        return Ok(wait);
                    }
                    self.clock = until;
                }
                Event::Waiting { until_ms: None } => return Err(Error::Conflict),
                Event::Dispatch(request) => {
                    if let Some(next) = self.dispatch(request, now)? {
                        return Ok(next);
                    }
                }
            }
        }
    }
}
