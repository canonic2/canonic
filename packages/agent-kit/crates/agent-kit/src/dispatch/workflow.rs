//! Durable workflows for a single trusted, private storage root. Hosts
//! authenticate triggers, choose the clock, execute steps and review results.
//! A committed claim without a result always requires reconciliation.
mod choice;
pub mod control;
pub mod hooks;
mod keyed;
pub mod schedule;
pub use choice::{Choice, Decision, Link};
pub use keyed::{Admission, Invocation, Parent};
#[cfg(feature = "workflow-sqlite")]
pub mod shared;
mod waits;
pub mod watch;
pub use waits::Question;

use crate::{Error, Result, storage};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
};

/// Standalone Node ESM module for rescanning trusted local workflow exports.
/// Write it to a private `.mjs` file and call `definitionSource` in your host.
/// The worker isolates the module cache only. The host supplies any OS sandbox.
pub const SOURCE_MODULE: &str = include_str!("workflow/source.mjs");

/// Stable names across restarts. Arguments are private application data.
#[derive(Serialize, Deserialize, Clone, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Step {
    pub name: String,
    pub kind: Kind,
    pub arguments: Value,
}

#[derive(Serialize, Deserialize, Clone, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Agent,
    Plugin,
    Code,
    /// A fixed shell action approved by the embedding application.
    Shell,
    Approval,
    /// A human choice. Supply private presentation data in the step arguments.
    Question(Question),
    Signal,
    /// A direct signal with a timeout in milliseconds from entry.
    TimedSignal(u64),
    /// Only a reserved inbox value or the inbox's expiry check can finish it.
    #[cfg(feature = "workflow-sqlite")]
    TimedInbox(u64),
    /// Relative to the time this step is entered, in host clock milliseconds.
    Delay(u64),
}

#[derive(Serialize, Deserialize, Clone, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Definition {
    pub name: String,
    pub version: String,
    pub steps: Vec<Step>,
}

#[derive(Serialize, Deserialize, Clone, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Trigger {
    Manual,
    Scheduled {
        due_ms: u64,
    },
    Webhook,
    /// An event authenticated by a local MCP subscription.
    McpEvent,
    /// An event observed on a host-defined source.
    Event {
        source: String,
    },
}

#[derive(Serialize, Deserialize, Clone, PartialEq, Eq, Debug)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Ready,
    Running,
    Waiting,
    Sleeping { until_ms: u64 },
    Paused,
    Failed,
    Cancelled,
    Completed,
}

#[derive(Serialize, Deserialize, Clone, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Run {
    schema: u8,
    store: String,
    definition: Definition,
    trigger: Trigger,
    key: String,
    input: Value,
    outputs: Vec<Value>,
    revision: u64,
    status: Status,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    wait_until_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    decisions: BTreeMap<String, Decision>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    preparation: Option<schedule::Preparation>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    invocation: Option<Invocation>,
}

enum Start {
    Exact,
    Resume,
    Prepare(schedule::Preparation),
    Keyed(Invocation),
}

/// Explicit result of a claimed action. Failed and ambiguous deliveries
/// never cause the library to repeat an effect.
pub enum Outcome {
    Complete(Value),
    Failed,
}

pub enum Signal {
    Approve,
    Reject,
    Answer {
        by: String,
        choice: String,
        reason: Option<String>,
    },
    Withdraw {
        by: String,
        reason: Option<String>,
    },
    Deliver(Value),
}

fn conflict() -> Error {
    Error::Conflict("Workflow version, state or receipt changed".into())
}

fn valid(name: &str) -> bool {
    !name.trim().is_empty() && name.len() <= 1024 && !name.chars().any(char::is_control)
}

impl Definition {
    fn valid(&self) -> bool {
        let mut names = BTreeSet::new();
        valid(&self.name)
            && valid(&self.version)
            && (1..=1024).contains(&self.steps.len())
            && self
                .steps
                .iter()
                .all(|s| valid(&s.name) && names.insert(&s.name) && s.kind.valid())
    }
}

impl Run {
    #[must_use]
    pub fn key(&self) -> &str {
        &self.key
    }
    #[must_use]
    pub fn status(&self) -> &Status {
        &self.status
    }
    #[must_use]
    pub fn revision(&self) -> u64 {
        self.revision
    }
    #[must_use]
    pub fn definition(&self) -> &Definition {
        &self.definition
    }
    #[must_use]
    pub fn trigger(&self) -> &Trigger {
        &self.trigger
    }
    #[must_use]
    pub fn input(&self) -> &Value {
        &self.input
    }
    #[must_use]
    pub fn outputs(&self) -> &[Value] {
        &self.outputs
    }
    #[must_use]
    pub fn current(&self) -> Option<&Step> {
        self.definition.steps.get(self.outputs.len())
    }

    /// Stable across claims, deployments and restarts in this store.
    #[must_use]
    pub fn id(&self) -> String {
        format!(
            "{}-{}",
            self.store,
            identity(&self.definition.name, &self.key)
        )
    }

    /// Use this key for a downstream idempotency check or subsequent lookup.
    #[must_use]
    pub fn operation_id(&self) -> String {
        format!("{}-{}-{}", self.id(), self.outputs.len(), self.revision)
    }

    fn check(&self) -> Result<()> {
        if !self.valid_invocation()
            || !valid(&self.key)
            || !self.definition.valid()
            || matches!(&self.trigger, Trigger::Event {source} if !valid(source))
            || self.outputs.len() > self.definition.steps.len()
            || !self.valid_deadline()
            || !self.valid_decisions()
            || self.preparation.as_ref().is_some_and(|p| !p.valid(self))
        {
            return Err(conflict());
        }
        match (&self.status, self.current().map(|step| &step.kind)) {
            (Status::Waiting, Some(kind)) if kind.waits() => Ok(()),
            (Status::Completed, None)
            | (Status::Cancelled, Some(_))
            | (Status::Sleeping { .. }, Some(Kind::Delay(_)))
            | (
                Status::Running | Status::Ready | Status::Paused | Status::Failed,
                Some(Kind::Agent | Kind::Code | Kind::Shell | Kind::Plugin),
            ) => Ok(()),
            _ => Err(conflict()),
        }
    }

    fn save(&self, path: &Path, expected: Option<&str>) -> Result<()> {
        self.check()?;
        let bytes = serde_json::to_string(self).map_err(|_| conflict())?;
        // Never replace a valid receipt with a value the decoder cannot reopen.
        if bytes.len() as u64 > storage::LIMIT
            || &serde_json::from_str::<Self>(&bytes).map_err(|_| conflict())? != self
        {
            return Err(conflict());
        }
        storage::write(path, &bytes, true, expected)
    }

    fn enter(&mut self, now_ms: u64) -> Result<()> {
        self.wait_until_ms = match self.current().and_then(|s| s.kind.timeout()) {
            Some(duration) => Some(now_ms.checked_add(duration).ok_or_else(conflict)?),
            None => None,
        };
        self.status = match self.current().map(|s| &s.kind) {
            Some(Kind::Delay(ms)) => Status::Sleeping {
                until_ms: now_ms.checked_add(*ms).ok_or_else(conflict)?,
            },
            Some(Kind::Agent | Kind::Code | Kind::Shell | Kind::Plugin) => Status::Ready,
            Some(_) => Status::Waiting,
            None => Status::Completed,
        };
        self.check()
    }

    fn advance(&mut self, output: Value, now_ms: u64) -> Result<()> {
        self.outputs.push(output);
        self.enter(now_ms)
    }
}

fn identity(name: &str, key: &str) -> String {
    let mut digest = Sha256::new();
    digest.update(name);
    digest.update([0]);
    digest.update(key);
    storage::hex(&digest.finalize())
}

/// One tenant's private directory. Keep definitions, inputs and checkpointed
/// results free of credentials and subject to the application's retention policy.
pub struct Store {
    root: PathBuf,
}

impl Store {
    /// # Errors
    /// Requires a trusted absolute directory without traversal or symlinks.
    pub fn new(root: PathBuf) -> Result<Self> {
        if !root.is_absolute()
            || root
                .components()
                .any(|c| c == std::path::Component::ParentDir)
        {
            return Err(conflict());
        }
        storage::safe(&root)?;
        Ok(Self { root })
    }

    fn path(&self, name: &str, key: &str) -> PathBuf {
        self.root.join(format!("{}.json", identity(name, key)))
    }

    fn read(&self, path: &Path) -> Result<Option<(Run, String)>> {
        let Some(bytes) = storage::read(path)? else {
            return Ok(None);
        };
        let run: Run = serde_json::from_str(&bytes).map_err(|_| conflict())?;
        run.check()?;
        if run.store != storage::identity(&self.root)
            || self.path(&run.definition.name, &run.key) != path
        {
            return Err(conflict());
        }
        Ok(Some((run, bytes)))
    }

    /// Rebuild a scheduler's work list after a restart. Inspect each run
    /// independently, then use its exact receipt to claim or reconcile.
    /// Nothing is executed or acknowledged during enumeration.
    ///
    /// # Errors
    /// Propagates malformed state, I/O and host callback failures.
    pub fn pending(&self, mut visit: impl FnMut(Run) -> Result<()>) -> Result<()> {
        storage::safe(&self.root)?;
        let entries = match std::fs::read_dir(&self.root) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(error.into()),
        };
        for entry in entries {
            let path = entry?.path();
            if path.extension().is_some_and(|ext| ext == "json")
                && let Some((run, _)) = self.read(&path)?
                && !matches!(run.status, Status::Completed | Status::Cancelled)
            {
                visit(run)?;
            }
        }
        Ok(())
    }

    /// Create once per workflow name and trigger key. Repeated delivery must
    /// identify the same definition, trigger and private input.
    ///
    /// # Errors
    /// Refuses early schedules, invalid steps, conflicting deliveries or I/O failure.
    pub fn start(
        &self,
        definition: Definition,
        key: &str,
        trigger: Trigger,
        input: Value,
        now_ms: u64,
    ) -> Result<Run> {
        self.begin(definition, key, trigger, input, now_ms, Start::Exact)
            .map(|admission| admission.run)
    }

    /// Treat retries of the same trigger and input as one delivery across
    /// deployments. An existing run always keeps its original definition,
    /// version, progress and claims. Review that version before dispatch.
    ///
    /// # Errors
    /// As for [`Self::start`]. Rewriting a version in place remains a conflict.
    pub fn start_or_resume(
        &self,
        definition: Definition,
        key: &str,
        trigger: Trigger,
        input: Value,
        now_ms: u64,
    ) -> Result<Run> {
        self.begin(definition, key, trigger, input, now_ms, Start::Resume)
            .map(|admission| admission.run)
    }

    fn begin(
        &self,
        definition: Definition,
        key: &str,
        trigger: Trigger,
        input: Value,
        now_ms: u64,
        mode: Start,
    ) -> Result<Admission> {
        if !valid(key)
            || !definition.valid()
            || matches!(&trigger, Trigger::Event {source} if !valid(source))
            || matches!(trigger, Trigger::Scheduled { due_ms } if due_ms > now_ms)
        {
            return Err(conflict());
        }
        let across_versions = !matches!(mode, Start::Exact);
        let (preparation, invocation) = match mode {
            Start::Prepare(plan) => (Some(plan), None),
            Start::Keyed(invocation) => (None, Some(invocation)),
            Start::Exact | Start::Resume => (None, None),
        };
        let mut run = Run {
            schema: if invocation.is_some() { 2 } else { 1 },
            store: storage::identity(&self.root),
            definition,
            trigger,
            key: key.into(),
            input,
            outputs: vec![],
            revision: 0,
            status: Status::Ready,
            wait_until_ms: None,
            decisions: BTreeMap::new(),
            preparation,
            invocation,
        };
        let name = &run.definition.name;
        let path = self.path(name, key);
        let _guard = storage::lock(&self.root, &storage::identity(&path))?;
        if let Some((prior, _)) = self.read(&path)? {
            if !prior.accepts_retry(&run, across_versions) {
                return Err(conflict());
            }
            return Ok(Admission {
                run: prior,
                created: false,
            });
        }
        run.enter(now_ms)?;
        run.save(&path, None)?;
        Ok(Admission { run, created: true })
    }

    /// Reopen the frozen version even after deploying a newer definition.
    ///
    /// # Errors
    /// Refuses missing, unsupported or invalid snapshots.
    pub fn load(&self, name: &str, key: &str) -> Result<Run> {
        if !valid(name) || !valid(key) {
            return Err(conflict());
        }
        Ok(self.read(&self.path(name, key))?.ok_or_else(conflict)?.0)
    }

    fn update(&self, expected: &Run, edit: impl FnOnce(&mut Run) -> Result<()>) -> Result<Run> {
        let name = &expected.definition.name;
        let path = self.path(name, &expected.key);
        let _guard = storage::lock(&self.root, &storage::identity(&path))?;
        let (mut current, before) = self.read(&path)?.ok_or_else(conflict)?;
        if &current != expected {
            return Err(conflict());
        }
        edit(&mut current)?;
        current.revision = current.revision.checked_add(1).ok_or_else(conflict)?;
        current.save(&path, Some(&before))?;
        Ok(current)
    }

    /// Claim one ready action durably before invoking any host code.
    ///
    /// # Errors
    /// Rejects a competing worker, stale receipt or non-ready run.
    pub fn claim(&self, run: &Run) -> Result<Run> {
        self.update(run, |r| {
            if r.status != Status::Ready {
                return Err(conflict());
            }
            r.status = Status::Running;
            Ok(())
        })
    }

    /// Invoke one host handler after persisting the claim. Handler errors
    /// leave a running receipt for reconciliation, even after restart.
    ///
    /// # Errors
    /// Propagates claim, host and result publication errors.
    pub fn execute(
        &self,
        run: &Run,
        handler: impl FnOnce(&Run) -> Result<(Outcome, u64)>,
    ) -> Result<Run> {
        let claimed = self.claim(run)?;
        let (outcome, now_ms) = handler(&claimed)?;
        self.finish(&claimed, outcome, now_ms)
    }

    /// Complete the exact outstanding claim or reconcile it after an
    /// independent lookup. Never infer failure from a missing response.
    ///
    /// # Errors
    /// Refuses an old claim, repeated completion and publication failure.
    pub fn finish(&self, claim: &Run, outcome: Outcome, now_ms: u64) -> Result<Run> {
        self.update(claim, |r| {
            if r.status != Status::Running {
                return Err(conflict());
            }
            match outcome {
                Outcome::Complete(value) => r.advance(value, now_ms)?,
                Outcome::Failed => r.status = Status::Failed,
            }
            Ok(())
        })
    }

    /// Deliver a host-authenticated decision or message to one named wait.
    ///
    /// # Errors
    /// Rejects wrong wait names, stale receipts and mismatched response kinds.
    pub fn signal(&self, run: &Run, name: &str, signal: Signal, now_ms: u64) -> Result<Run> {
        self.update(run, |r| match (r.wait_kind(name)?, signal) {
            (Kind::Approval, Signal::Approve) => r.advance(Value::Bool(true), now_ms),
            (Kind::Approval, Signal::Reject) => {
                r.status = Status::Cancelled;
                Ok(())
            }
            (Kind::Signal, Signal::Deliver(value)) => r.advance(value, now_ms),
            (Kind::TimedSignal(_), Signal::Deliver(value)) => r.deliver(value, now_ms),
            (Kind::Question(question), Signal::Answer { by, choice, reason }) => {
                let answer = question.answer(choice, reason)?;
                r.decisions
                    .insert(name.to_owned(), Decision::Answered { by, at_ms: now_ms });
                r.advance(answer, now_ms)
            }
            (Kind::Question(_), Signal::Withdraw { by, reason }) => {
                r.decisions.insert(
                    name.to_owned(),
                    Decision::Withdrawn {
                        by,
                        at_ms: now_ms,
                        reason,
                    },
                );
                r.advance(Value::Null, now_ms)
            }
            _ => Err(conflict()),
        })
    }

    /// Advance a persisted timer only after its deadline.
    ///
    /// # Errors
    /// Refuses early, duplicate or mismatched wakeups.
    pub fn wake(&self, run: &Run, now_ms: u64) -> Result<Run> {
        self.update(run, |r| {
            if !matches!(r.status,Status::Sleeping{until_ms} if until_ms<=now_ms) {
                return Err(conflict());
            }
            r.advance(Value::Null, now_ms)
        })
    }

    /// Pause pending work, resume a pause or an explicitly reconciled failure,
    /// or cancel an idle run. A running effect requires reconciliation first.
    ///
    /// # Errors
    /// Rejects stale and unsupported transitions.
    pub fn control(&self, run: &Run, target: Status) -> Result<Run> {
        self.update(run, |r| {
            match (&r.status, &target) {
                (Status::Ready, Status::Paused)
                | (Status::Paused | Status::Failed, Status::Ready)
                | (
                    Status::Paused
                    | Status::Failed
                    | Status::Ready
                    | Status::Waiting
                    | Status::Sleeping { .. },
                    Status::Cancelled,
                ) => {}
                _ => return Err(conflict()),
            }
            if let Some(plan) = &mut r.preparation {
                plan.clear_slot();
            }
            r.wait_until_ms = None;
            r.status = target;
            Ok(())
        })
    }
}
