//! Deterministic execution driven by host time and explicit receipts.
mod lane;

use crate::action::{Action, Capability, Vars};
use crate::contract::Contract;
use crate::plan::{self, Error, Step, Workflow};
use crate::template::Environment;
use canonic_workflow_kit_core::{MAX_DATA, cost};
use lane::{Lane, Progress};
use serde_json::{Map, Value};
use std::collections::BTreeSet;
use std::sync::Arc;

/// A host receives this once. Match the result to this run and ticket,
/// never just a step name (loop iterations can share names).
#[derive(Debug)]
pub struct Dispatch {
    pub ticket: u64,
    pub step: String,
    pub line: usize,
    pub description: String,
    pub attempt: u32,
    /// A live approval has no execution deadline. Timed actions use the run clock.
    pub deadline_ms: Option<u64>,
    pub action: Action,
    pub env: Vars,
    /// Environment variable to host secret alias, never the secret itself.
    pub secret_env: Vars,
    /// What a successful result must look like. The run checks it again.
    pub output: Option<Arc<Contract>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FailureKind {
    /// A definite error. It cannot be retried automatically.
    Failed,
    /// The host knows the operation did not take effect.
    Transient,
    /// The operation may have run. Never retry or continue.
    Unknown,
    Denied,
    TimedOut,
    Cancelled,
    Invalid,
}

#[derive(Debug)]
pub enum Completion {
    Success(Value),
    /// Explicit host approval. A normal boolean result cannot approve a step.
    Approved,
    /// Use a safe diagnostic without secret values or remote response bodies.
    Failure(FailureKind, String),
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{step} at line {line}: {message}")]
pub struct Failure {
    pub kind: FailureKind,
    pub step: String,
    pub line: usize,
    pub message: String,
}

impl Step {
    fn fault(&self, kind: FailureKind, message: impl Into<String>) -> Failure {
        Failure {
            kind,
            step: self.id.clone(),
            line: self.line,
            message: message.into(),
        }
    }

    fn invalid(&self, message: impl Into<String>) -> Failure {
        self.fault(FailureKind::Invalid, message)
    }
}

/// Poll repeatedly until waiting or finished. A host may dispatch in parallel
/// or serialize requests. It must enforce the deadline while doing I/O.
#[derive(Debug)]
pub enum Event {
    Dispatch(Dispatch),
    /// No timer is needed when all remaining work awaits a human answer.
    Waiting {
        until_ms: Option<u64>,
    },
    Complete(Value),
    Failed(Failure),
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum RunError {
    #[error("run has ended")]
    Finished,
    #[error("unknown or already settled ticket")]
    UnknownTicket,
    #[error("the monotonic clock went backwards")]
    Time,
}

struct Context<'a> {
    workflow: &'a Workflow,
    now: u64,
    next_ticket: u64,
    remaining: usize,
    bytes: usize,
    lanes: usize,
}

impl Context<'_> {
    fn charge(&mut self, value: &Value) -> Result<(), String> {
        self.bytes = self
            .bytes
            .checked_sub(cost(value)?)
            .ok_or("run data limit exceeded")?;
        Ok(())
    }
}

pub struct Run<'a> {
    root: Lane,
    context: Context<'a>,
    failure: Option<Failure>,
    finished: bool,
}

impl Workflow {
    /// Bind a fresh run. The caller supplies an independent grant set.
    /// Resolve the declared fixtures, secrets and connection aliases using
    /// the host's policy before acting on any returned request.
    ///
    /// # Errors
    /// Rejects missing grants, unknown inputs, absent required values and type mismatches.
    pub fn start(
        &self,
        inputs: Map<String, Value>,
        grants: &BTreeSet<Capability>,
    ) -> Result<Run<'_>, Error> {
        if let Some(capability) = self.required().difference(grants).next() {
            return Err(Error::document(format!("host denied {capability:?}")));
        }
        let values = plan::bind(self.inputs(), inputs).map_err(Error::document)?;
        let env = Environment {
            inputs: Arc::new(Value::Object(values)),
            ..Environment::default()
        };
        Ok(Run {
            root: Lane::new(self.root.body.clone(), env),
            context: Context {
                workflow: self,
                now: 0,
                next_ticket: 1,
                remaining: 10_000,
                bytes: MAX_DATA,
                lanes: 1,
            },
            failure: None,
            finished: false,
        })
    }
}

impl Run<'_> {
    fn advance(&mut self, now: u64) -> Result<(), RunError> {
        if self.finished {
            return Err(RunError::Finished);
        }
        if now < self.context.now {
            return Err(RunError::Time);
        }
        self.context.now = now;
        if self.failure.is_none() {
            self.failure = self.root.expired(now);
        }
        Ok(())
    }

    /// # Errors
    /// A run emits a terminal event once. Supply monotonically increasing
    /// elapsed milliseconds, measured by the same clock for each receipt.
    pub fn poll(&mut self, now_ms: u64) -> Result<Event, RunError> {
        self.advance(now_ms)?;
        let result = if let Some(failure) = self.failure.take() {
            Err(failure)
        } else {
            self.root.poll(&mut self.context, 0)
        };
        Ok(match result {
            Ok(Progress::Dispatch(dispatch)) => Event::Dispatch(*dispatch),
            Ok(Progress::Waiting(until_ms)) => Event::Waiting { until_ms },
            Ok(Progress::Done(value)) => {
                self.finished = true;
                Event::Complete(value)
            }
            Err(failure) => {
                self.finished = true;
                Event::Failed(failure)
            }
        })
    }

    /// Settle exactly one in-flight request. A late receipt cannot replace
    /// a timeout. Poll for the next event, including any workflow failure.
    ///
    /// # Errors
    /// Unknown tickets and duplicate replies never advance another step.
    pub fn complete(
        &mut self,
        ticket: u64,
        now_ms: u64,
        result: Completion,
    ) -> Result<(), RunError> {
        if self.finished || self.failure.is_some() {
            return Err(RunError::Finished);
        }
        if self.root.pending(ticket).is_none() {
            return Err(RunError::UnknownTicket);
        }
        self.advance(now_ms)?;
        if self.failure.is_some() {
            return Err(RunError::Finished);
        }
        let lane = self.root.pending(ticket).ok_or(RunError::UnknownTicket)?;
        self.failure = lane.finish(&mut self.context, result).err();
        Ok(())
    }

    /// A pending terminal error, for hosts draining a group of outstanding
    /// receipts before they start more I/O. Polling consumes the failure.
    #[must_use]
    pub fn failure(&self) -> Option<&Failure> {
        self.failure.as_ref()
    }

    /// Stop before any further dispatch. The host must also stop its outstanding I/O.
    pub fn cancel(&mut self) {
        if !self.finished && self.failure.is_none() {
            self.failure = Some(Failure {
                kind: FailureKind::Cancelled,
                step: String::new(),
                line: 1,
                message: "run cancelled".into(),
            });
        }
    }

    /// Earliest outstanding action deadline on the run clock. While a host
    /// is preparing a dispatch it may need to stop for a different step.
    /// Poll again at this instant to obtain the failure and its source line.
    #[must_use]
    pub fn next_deadline_ms(&self) -> Option<u64> {
        self.root.next_deadline()
    }

    /// Tickets the host still needs to finish or cancel, including after failure.
    #[must_use]
    pub fn outstanding(&self) -> Vec<u64> {
        let mut out = Vec::new();
        self.root.outstanding(&mut out);
        out
    }
}
