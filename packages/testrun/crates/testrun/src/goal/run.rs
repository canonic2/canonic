//! Execute one Workflow Kit plan and collect isolated, redacted evidence.

pub(crate) mod browser;
pub(crate) mod browser_session;
pub(crate) mod device_session;
mod mobile;
mod pictures;
#[cfg(test)]
mod session_tests;
pub(super) mod workflow;

use super::arguments::Mask;
use super::workflow::Prepared;
use crate::error::Error;
use crate::isolation::Violation;
use crate::program::config::CliProject;
use crate::program::{Context, Kind, Launch, Session, WaitFor, binary::Binaries, command};
use crate::snapshot::{self, Outcome as SnapshotOutcome};
use serde::Serialize;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Default bound of one goal.
pub(crate) const GOAL_TIMEOUT: Duration = Duration::from_secs(300);
/// Output a failure reports inline.
const EVIDENCE_BYTES: usize = 8 * 1024;
/// Transcript bytes kept as failure evidence.
const TRANSCRIPT_BYTES: usize = 1024 * 1024;
/// Changed files a failure lists.
const FILE_CHANGES: usize = 500;

/// How to run goals.
#[derive(Clone)]
pub(crate) struct Options {
    /// The suite configuration stays at --root even when the app is nested.
    pub(crate) signing_root: PathBuf,
    pub(crate) signing_config: Option<PathBuf>,
    pub(crate) update_snapshots: bool,
    pub(crate) keep_failed: bool,
    pub(crate) binaries: Binaries,
    pub(crate) timeout: Duration,
    pub(crate) build: bool,
    /// The worker's service fixtures, shared by every goal it runs.
    pub(crate) services: crate::fixture::service::Pool,
    /// Argument and secret values every goal can declare.
    pub(crate) inputs: Arc<super::arguments::Inputs>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub(crate) struct Review {
    pub(crate) line: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) section: Option<String>,
    pub(crate) text: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) screenshot: Option<String>,
}

/// A goal's status.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Status {
    Passed,
    Failed,
}

/// Why a goal failed.
#[derive(Clone, Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Failure {
    pub(crate) line: usize,
    /// The workflow name.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) section: Option<String>,
    pub(crate) step: String,
    pub(crate) message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) diff: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) output: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) screen: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) pending: Option<PathBuf>,
}

/// The result of one goal.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct GoalResult {
    pub(crate) path: PathBuf,
    pub(crate) status: Status,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) failure: Option<Failure>,
    pub(crate) tags: Vec<String>,
    pub(crate) duration_ms: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) kept_root: Option<PathBuf>,
    pub(crate) violations: Vec<Violation>,
    pub(crate) leftovers: Vec<crate::isolation::group::Leftover>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) isolation: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) fixture: Option<Value>,
    pub(crate) snapshots: SnapshotCounts,
    /// Attempts a suite made; set by the suite.
    pub(crate) attempts: u32,
    /// Questions left for a person or agent; a goal that ran through holds
    /// them instead of a plain pass.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub(crate) reviews: Vec<Review>,
    /// What a failed goal leaves behind for diagnosis, a goal with
    /// questions for its reviewer, and any goal that took screenshots.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) evidence: Option<Evidence>,
}

impl GoalResult {
    /// A result for the goal at `path` before any step ran.
    pub(crate) fn new(path: &Path, status: Status, failure: Option<Failure>) -> Self {
        Self {
            path: path.to_owned(),
            status,
            failure,
            tags: Vec::new(),
            duration_ms: 0,
            kept_root: None,
            violations: Vec::new(),
            leftovers: Vec::new(),
            isolation: None,
            fixture: None,
            snapshots: SnapshotCounts::default(),
            attempts: 1,
            reviews: Vec::new(),
            evidence: None,
        }
    }

    /// Masks secrets in everything a report can show.
    fn mask(&mut self, mask: &Mask) {
        if mask.is_empty() {
            return;
        }
        if let Some(failure) = &mut self.failure {
            mask.hide(&mut failure.message);
            let optional = [&mut failure.diff, &mut failure.output, &mut failure.screen];
            for text in optional.into_iter().flatten() {
                mask.hide(text);
            }
        }
        for review in &mut self.reviews {
            mask.hide(&mut review.text);
        }
        for violation in &mut self.violations {
            mask.hide(&mut violation.target);
            mask.hide(&mut violation.detail);
            if let Some(process) = &mut violation.process {
                mask.hide(process);
            }
        }
        for leftover in &mut self.leftovers {
            mask.hide(&mut leftover.command);
        }
        if let Some(evidence) = &mut self.evidence {
            mask.hide(&mut evidence.transcript);
            mask.hide_value(&mut evidence.files);
            for program in &mut evidence.programs {
                mask.hide_value(program);
            }
            // A recording keeps output in the pieces it arrived in, where a
            // secret can be split beyond recognition.
            evidence.casts.clear();
        }
    }
}

/// Evidence kept when a goal fails, needs a review or took a screenshot.
#[derive(Clone, Debug, Default, Serialize)]
pub(crate) struct Evidence {
    /// Every program the goal started: its line, kind, argv and environment.
    pub(crate) programs: Vec<Value>,
    /// Files added, changed or removed in the working directory.
    pub(crate) files: Value,
    /// Redacted program output in execution order.
    #[serde(skip)]
    pub(crate) transcript: String,
    /// asciinema v2 recordings of terminal programs; written as files.
    #[serde(skip)]
    pub(crate) casts: Vec<String>,
    /// Pages the goal kept with `screenshot`, and the one a step failed on;
    /// written as files.
    #[serde(skip)]
    pub(crate) screenshots: Vec<browser::Screenshot>,
}

/// Size and modification time of every file, to diff a tree cheaply.
type Fingerprint = BTreeMap<String, (u64, Option<std::time::SystemTime>)>;

/// Snapshot outcomes of one goal.
#[derive(Clone, Debug, Default, Serialize)]
pub(crate) struct SnapshotCounts {
    pub(crate) matched: u32,
    pub(crate) new: u32,
    pub(crate) changed: u32,
    pub(crate) updated: u32,
}

/// Surface to capture if the current step fails.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Showing {
    Nothing,
    Page,
    Terminal,
}

/// Which output to include with a failure.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Latest {
    None,
    Run,
    Session(Kind),
}

/// A terminal or MCP program a goal keeps open.
#[derive(Clone)]
struct Program {
    session: Arc<Session>,
    /// The goal line that started it.
    line: usize,
}

/// Bound a driver request by the remaining step and suite time.
fn driver_budget(now: Instant, goal: Instant, step: Instant) -> Duration {
    goal.min(step).saturating_duration_since(now)
}

struct Runner<'a> {
    project: &'a CliProject,
    options: &'a Options,
    goal: &'a Prepared,
    deadline: Instant,
    step_deadline: Instant,
    context: Option<Arc<Context>>,
    /// At most one terminal and one MCP program, in the order they started.
    programs: Vec<Program>,
    /// IDs of the sessions that were ended and whose evidence is kept.
    ended: std::collections::HashSet<String>,
    browsers: browser::Browsers,
    devices: mobile::Devices,
    showing: Showing,
    latest: Latest,
    last_run: Option<command::Outcome>,
    store: snapshot::Store,
    snapshots: SnapshotCounts,
    violations: Vec<Violation>,
    first_violation_line: Option<usize>,
    leftovers: Vec<crate::isolation::group::Leftover>,
    isolation: Option<Value>,
    line: usize,
    evidence: Evidence,
    baseline: Option<Fingerprint>,
}

/// Boxed so step results stay small; a failure is the rare path.
type Step0 = Result<(), Box<Failure>>;

/// Runs the goal at `path`.
pub(crate) async fn run(project: &CliProject, path: &Path, options: &Options) -> GoalResult {
    let started = Instant::now();
    let mut goal = match super::load(&project.root, path, &options.inputs) {
        Ok(goal) => goal,
        Err(error) => {
            let mut result = GoalResult::new(path, Status::Failed, Some(*error));
            result.tags = super::tags(&project.root, path).unwrap_or_default();
            return result;
        }
    };
    let mut result = GoalResult::new(path, Status::Passed, None);
    result.tags = goal.plan.tags().to_vec();
    let mut timeout = options.timeout;
    if !goal.grants.is_empty() {
        let deadline = started + options.timeout;
        if goal
            .grants
            .resolve(&mut goal.mask, deadline)
            .await
            .is_none()
        {
            result.status = Status::Failed;
            result.failure = Some(Failure {
                message: "Could not authorize the selected test credential".into(),
                ..Failure::default()
            });
            return result;
        }
        timeout = deadline.saturating_duration_since(Instant::now());
    }
    let mut runner = Runner::new(project, path, options, &goal);
    let mut programs = workflow::Programs::default();
    let mut outcome =
        match tokio::time::timeout(timeout, runner.execute(&mut result.reviews, &mut programs))
            .await
        {
            Ok(outcome) => outcome,
            Err(_) => Err(runner.failure(
                runner.line,
                format!(
                    "The goal did not finish within {} s",
                    options.timeout.as_secs()
                ),
            )),
        };
    if outcome.is_err() && runner.showing == Showing::Terminal {
        // A close can restore the main screen. Freeze the visible one first.
        if let Err(reason) = runner
            .program_picture(runner.line, super::page::FAILURE_SCREENSHOT, Kind::Terminal)
            .await
        {
            runner.keep_transcript(&format!(
                "Terminal screenshot skipped ({})\n",
                reason.message
            ));
        }
    }
    // The outer timeout can interrupt either execution or its cleanup.
    programs
        .cancel(|line, job| runner.cancelled_job(line, job))
        .await;
    if let Err(failure) = &mut outcome
        && runner.showing == Showing::Page
    {
        runner.page_evidence(failure).await;
    }
    // A goal that stopped early still has its browsers, and already says why
    // it stopped.
    let _ = runner.browsers.close().await;
    let _ = runner.devices.close().await;
    runner.end_programs().await;
    if let Err(failure) = outcome {
        result.status = Status::Failed;
        result.failure = Some(*failure);
    }
    if let Some(context) = &runner.context {
        result.fixture = context
            .fixture
            .as_ref()
            .map(crate::fixture::Prepared::describe);
        let judged = result.status == Status::Passed && !result.reviews.is_empty();
        let pictured = !runner.evidence.screenshots.is_empty();
        if result.status == Status::Failed || judged || pictured {
            let mut evidence = std::mem::take(&mut runner.evidence);
            evidence.files = runner.file_changes(&context.work());
            result.evidence = Some(evidence);
        }
        let keep = result.status == Status::Failed && options.keep_failed;
        result.kept_root = context.finish(keep);
    }
    result.violations = runner.violations;
    result.leftovers = runner.leftovers;
    result.isolation = runner.isolation;
    result.snapshots = runner.snapshots;
    result.duration_ms = started.elapsed().as_millis() as u64;
    result.mask(&goal.mask);
    result
}

impl<'a> Runner<'a> {
    fn new(project: &'a CliProject, path: &Path, options: &'a Options, goal: &'a Prepared) -> Self {
        let deadline = Instant::now() + options.timeout;
        Self {
            project,
            options,
            goal,
            deadline,
            step_deadline: deadline,
            context: None,
            programs: Vec::new(),
            ended: std::collections::HashSet::new(),
            browsers: browser::Browsers::default(),
            devices: mobile::Devices::new(crate::drivers::Device::for_project(
                &options.signing_root,
                options.signing_config.as_deref(),
            )),
            showing: Showing::Nothing,
            latest: Latest::None,
            last_run: None,
            store: snapshot::Store::for_goal(path, options.update_snapshots),
            snapshots: SnapshotCounts::default(),
            violations: Vec::new(),
            first_violation_line: None,
            leftovers: Vec::new(),
            isolation: None,
            line: 0,
            evidence: Evidence::default(),
            baseline: None,
        }
    }
}

impl Runner<'_> {
    fn failure(&self, line: usize, message: impl Into<String>) -> Box<Failure> {
        let mut failure = Box::new(Failure {
            line,
            section: self.goal.section(),
            step: self
                .goal
                .source
                .lines()
                .nth(line.wrapping_sub(1))
                .map(|s| s.trim().to_owned())
                .unwrap_or_default(),
            message: message.into(),
            ..Failure::default()
        });
        match self.latest {
            Latest::Run => {
                if let Some(outcome) = &self.last_run {
                    let mut combined = String::from_utf8_lossy(&outcome.stdout).into_owned();
                    combined.push_str(&String::from_utf8_lossy(&outcome.stderr));
                    self.goal.mask.hide(&mut combined);
                    failure.output =
                        Some(self.redact(crate::program::tail(&combined, EVIDENCE_BYTES)));
                }
            }
            Latest::Session(kind) => {
                if let Some(Program { session, .. }) = self.program(kind) {
                    failure.output = Some(self.redact(&self.session_tail(session, EVIDENCE_BYTES)));
                }
                failure.screen = self
                    .program(Kind::Terminal)
                    .and_then(|program| program.session.screen_text())
                    .map(|s| self.shown(&s));
            }
            Latest::None => {}
        }
        failure
    }

    fn redact(&self, text: &str) -> String {
        match &self.context {
            Some(context) => context.redaction().apply(text),
            None => text.to_owned(),
        }
    }

    /// `text` as results, evidence and snapshots show it. Masking comes
    /// first: redaction could replace part of a secret and expose the rest.
    fn shown(&self, text: &str) -> String {
        self.redact(&self.goal.mask.apply(text))
    }

    /// The last `limit` bytes of a session's output. Secrets are masked
    /// before the cut, which could otherwise leave the end of one behind.
    fn session_tail(&self, session: &Session, limit: usize) -> String {
        let state = session.shared.lock();
        if self.goal.mask.is_empty() {
            return state.transcript.tail(limit);
        }
        let masked = self.goal.mask.apply(&state.transcript.tail(usize::MAX));
        crate::program::tail(&masked, limit).to_owned()
    }

    fn context(&self) -> &Arc<Context> {
        self.context
            .as_ref()
            .expect("the goal context exists before steps run")
    }

    fn driver_timeout(&self) -> Duration {
        driver_budget(Instant::now(), self.deadline, self.step_deadline)
    }

    fn remaining(&self) -> Duration {
        self.deadline.saturating_duration_since(Instant::now())
    }

    async fn execute(
        &mut self,
        reviews: &mut Vec<Review>,
        programs: &mut workflow::Programs,
    ) -> Step0 {
        let (fixture, services) = self.prepare_fixtures().await?;
        let context = Context::create(
            self.project.clone(),
            fixture.as_deref().map(|name| (name, &[][..])),
            services,
            self.options.binaries.clone(),
            self.options.build,
            "goal",
        )
        .await
        .map_err(|error| self.failure(self.line, setup_message(&error)))?;
        self.context = Some(context.clone());
        self.baseline = Some(fingerprint(&context.work()));
        let ran_all = self.run_workflow(reviews, programs).await?;
        self.showing = Showing::Nothing;
        // Pages and apps close before programs that might be serving them.
        self.devices
            .close()
            .await
            .map_err(|e| self.failure(self.line, format!("Cannot disconnect the device: {e}")))?;
        if let Err(message) = self.browsers.close().await {
            return Err(self.failure(self.line, format!("The browser did not close: {message}")));
        }
        self.end_programs().await;
        self.check_violations()?;
        if ran_all {
            let unused = self.store.unused();
            if !unused.is_empty() {
                return Err(self.failure(
                    0,
                    format!(
                        "Snapshots no step uses: {}; delete them or add the steps",
                        unused.join(", ")
                    ),
                ));
            }
        }
        Ok(())
    }

    async fn prepare_fixtures(
        &mut self,
    ) -> Result<(Option<String>, crate::fixture::service::Services), Box<Failure>> {
        let mut fixture = None;
        let mut services = crate::fixture::service::Services::default();
        for name in self.goal.plan.fixtures() {
            let spec = self.project.config.fixtures.get(name).ok_or_else(|| {
                self.failure(
                    1,
                    format!("Fixture `{name}` is not declared under cli.fixtures"),
                )
            })?;
            if spec.service.is_some() {
                services
                    .ensure_shared(&self.options.services, self.project, name)
                    .await
                    .map_err(|error| self.failure(1, error.message))?;
            } else if fixture.replace(name.clone()).is_some() {
                return Err(self.failure(1, "A workflow uses at most one tree fixture"));
            }
        }
        Ok((fixture, services))
    }

    /// Keeps new `violations` of the program started at goal `line`.
    fn collect(&mut self, line: usize, violations: &[Violation]) {
        for violation in violations {
            if !self
                .violations
                .iter()
                .any(|v| v.operation == violation.operation && v.target == violation.target)
            {
                self.violations.push(violation.clone());
                self.first_violation_line.get_or_insert(line);
            }
        }
    }

    fn collect_session(&mut self, Program { session, line }: &Program) {
        self.collect(*line, &session.live_violations());
        let exit = session.shared.lock().exit.clone();
        if let Some(exit) = exit {
            self.collect(*line, &exit.violations);
            self.leftovers.extend(exit.leftovers);
        }
    }

    /// Closes a session and keeps its violations, output and recording.
    async fn end_session(&mut self, program: &Program) {
        let session = &program.session;
        // A program ended by `close` stays open to checks until the goal ends.
        if self.ended.contains(&session.id) {
            return;
        }
        session.close(false).await;
        // Only now: when the goal's time runs out while it closes, the end of
        // the goal still collects it.
        self.ended.insert(session.id.clone());
        self.collect_session(program);
        let tail = self.session_tail(session, TRANSCRIPT_BYTES);
        let cast = if self.goal.mask.is_empty() && self.project.config.redact.is_empty() {
            session.shared.lock().transcript.cast()
        } else {
            None
        };
        self.keep_transcript(&format!("--- {}\n{tail}\n", session.id));
        if let Some(cast) = cast {
            self.evidence.casts.push(cast);
        }
    }

    /// Closes every program, the last one started first: it may use an
    /// earlier one.
    async fn end_programs(&mut self) {
        while let Some(program) = self.programs.last().cloned() {
            self.end_session(&program).await;
            self.programs.pop();
        }
    }

    /// Notes a started program for failure evidence, redacted.
    fn note_program(
        &mut self,
        line: usize,
        kind: Kind,
        argv: &[String],
        env: &Value,
        removed: &[String],
    ) {
        let environment: BTreeMap<&str, String> = env
            .as_object()
            .map(|vars| {
                vars.iter()
                    .map(|(k, v)| (k.as_str(), self.shown(v.as_str().unwrap_or_default())))
                    .collect()
            })
            .unwrap_or_default();
        let program = json!({
            "line":line,"kind":kind,
            "argv":argv.iter().map(|w| self.shown(w)).collect::<Vec<_>>(),
            "environment":environment,
            "removedEnvironment":{"names":removed.iter().take(32).collect::<Vec<_>>(),"total":removed.len()},
        });
        self.evidence.programs.push(program);
    }

    /// Appends redacted text to the transcript evidence.
    fn keep_transcript(&mut self, text: &str) {
        let room = TRANSCRIPT_BYTES.saturating_sub(self.evidence.transcript.len());
        if room == 0 {
            return;
        }
        let text = self.shown(text);
        self.evidence
            .transcript
            .push_str(&text[..text.floor_char_boundary(room)]);
    }

    /// Files added, changed or removed in `work` since the steps began.
    fn file_changes(&self, work: &Path) -> Value {
        let Some(before) = &self.baseline else {
            return Value::Null;
        };
        let after = fingerprint(work);
        let mut changes = BTreeMap::<&str, Vec<&str>>::new();
        for (path, stamp) in &after {
            match before.get(path) {
                None => changes.entry("added").or_default().push(path),
                Some(old) if old != stamp => changes.entry("changed").or_default().push(path),
                Some(_) => {}
            }
        }
        for path in before.keys().filter(|path| !after.contains_key(*path)) {
            changes.entry("removed").or_default().push(path);
        }
        let total: usize = changes.values().map(Vec::len).sum();
        let mut value = json!({"total":total});
        for (kind, paths) in changes {
            value[kind] = json!(paths.into_iter().take(FILE_CHANGES).collect::<Vec<_>>());
        }
        value
    }

    /// Report a guard violation at the program that caused it.
    fn check_violations(&self) -> Step0 {
        let Some(line) = self.first_violation_line else {
            return Ok(());
        };
        let line = if line == 0 { self.line.max(1) } else { line };
        let unexpected: Vec<String> = self
            .violations
            .iter()
            .map(|v| format!("{} {}", v.operation, self.shown(&v.target)))
            .collect();
        Err(self.failure(
            line,
            format!(
                "The isolation policy does not allow: {}",
                unexpected.join(", ")
            ),
        ))
    }

    fn program(&self, kind: Kind) -> Option<&Program> {
        self.programs
            .iter()
            .find(|program| program.session.kind == kind)
    }

    /// The active program for this kind.
    fn session(&self, line: usize, kind: Kind) -> Result<Arc<Session>, Box<Failure>> {
        self.program(kind)
            .map(|program| program.session.clone())
            .ok_or_else(|| {
                self.failure(
                    line,
                    match kind {
                        Kind::Terminal => "Open a terminal first",
                        Kind::Mcp => "Start a server with `mcp_start` first",
                        Kind::Command => "Run a command first",
                    },
                )
            })
    }

    async fn act(&mut self, line: usize, kind: Kind, action: Value) -> Result<Value, Box<Failure>> {
        let session = self.session(line, kind)?;
        session
            .act(&action)
            .await
            .map_err(|error| self.failure(line, error.message))
    }

    async fn prepare_command(
        &mut self,
        line: usize,
        argv: &[String],
        env: BTreeMap<String, String>,
    ) -> Result<crate::isolation::Prepared, Box<Failure>> {
        let (prepared, _) = self
            .context()
            .prepare(Kind::Command, argv.to_vec(), env)
            .await
            .map_err(|error| self.failure(line, setup_message(&error)))?;
        self.isolation
            .get_or_insert_with(|| json!(prepared.applied));
        let removed = crate::isolation::environment::removed_names(&prepared.env);
        self.note_program(
            line,
            Kind::Command,
            argv,
            &prepared.describe_env(),
            &removed,
        );
        Ok(prepared)
    }

    fn record_command(&mut self, line: usize, argv: &[String], outcome: &command::Outcome) {
        let mut text = format!(
            "$ {}\n",
            argv.iter()
                .map(|w| canonic_driver_kit::element::quote_word(w))
                .collect::<Vec<_>>()
                .join(" ")
        );
        text.push_str(&String::from_utf8_lossy(&outcome.stdout));
        text.push_str(&String::from_utf8_lossy(&outcome.stderr));
        text.push_str(&format!("\n? {}\n", outcome.describe_status()));
        self.keep_transcript(&text);
        self.collect(line, &outcome.violations);
    }

    fn finish_command(&mut self, line: usize, argv: &[String], outcome: command::Outcome) -> Step0 {
        self.record_command(line, argv, &outcome);
        let timed_out = outcome.timed_out;
        self.last_run = Some(outcome);
        self.latest = Latest::Run;
        if timed_out {
            return Err(self.failure(line, "The command did not finish before the goal's timeout"));
        }
        Ok(())
    }

    async fn start(&mut self, line: usize, kind: Kind, launch: Launch) -> Step0 {
        if let Some(previous) = self.program(kind).cloned() {
            self.end_session(&previous).await;
            self.programs.retain(|program| program.session.kind != kind);
        }
        let context = self.context().clone();
        let id = format!("{}:goal-{}", kind.name(), uuid::Uuid::new_v4());
        let argv = launch
            .url
            .clone()
            .map_or_else(|| launch.argv.clone(), |url| vec![url]);
        let session = Session::start(id, kind, context, launch, false)
            .await
            .map_err(|error| self.failure(line, setup_message(&error)))?;
        self.isolation.get_or_insert_with(|| json!(session.applied));
        self.note_program(line, kind, &argv, &session.env, &session.removed_env);
        self.programs.push(Program { session, line });
        self.latest = Latest::Session(kind);
        Ok(())
    }

    async fn wait_for(
        &self,
        line: usize,
        session: &Session,
        wait: WaitFor,
        within: Duration,
    ) -> Step0 {
        let timeout = within.min(self.remaining());
        let observation = session
            .wait(
                &wait,
                timeout,
                None,
                crate::program::transcript::READ_DEFAULT,
            )
            .await
            .map_err(|error| self.failure(line, error.message))?;
        if observation["outcome"] != "settled" {
            let reason = match observation["outcome"].as_str() {
                Some("still_running") => format!("not met within {} ms", timeout.as_millis()),
                Some(other) => format!("the program {other} first"),
                None => "not met".into(),
            };
            return Err(self.failure(line, format!("The wait was {reason}")));
        }
        Ok(())
    }

    fn snapshot(&mut self, line: usize, name: &str, text: &str) -> Step0 {
        match self
            .store
            .check(name, &self.shown(text))
            .map_err(|error| self.failure(line, error.message))?
        {
            SnapshotOutcome::Matched => self.snapshots.matched += 1,
            SnapshotOutcome::Updated => self.snapshots.updated += 1,
            SnapshotOutcome::New(pending) => {
                self.snapshots.new += 1;
                let mut failure = self.failure(
                    line,
                    format!(
                        "Snapshot `{name}` is new; review it and run `testrun snapshot accept`"
                    ),
                );
                failure.pending = Some(pending);
                return Err(failure);
            }
            SnapshotOutcome::Changed { pending, diff } => {
                self.snapshots.changed += 1;
                let mut failure = self.failure(
                    line,
                    format!("Snapshot `{name}` changed; accept the pending file if the change is intended"),
                );
                failure.diff = Some(diff);
                failure.pending = Some(pending);
                return Err(failure);
            }
        }
        Ok(())
    }
}

fn setup_message(error: &Error) -> String {
    match &error.details {
        Some(details) if details.get("recovery").is_some() => {
            format!(
                "{} {}",
                error.message,
                details["recovery"].as_str().unwrap_or_default()
            )
        }
        _ => error.message.clone(),
    }
}

/// The size and modification time of every file under `dir`; symlinks are
/// not followed.
fn fingerprint(dir: &Path) -> Fingerprint {
    let mut files = Fingerprint::new();
    let mut stack = vec![dir.to_owned()];
    while let Some(current) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&current) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(metadata) = std::fs::symlink_metadata(&path) else {
                continue;
            };
            if metadata.is_dir() {
                stack.push(path);
            } else if let Ok(relative) = path.strip_prefix(dir) {
                files.insert(
                    relative.to_string_lossy().replace('\\', "/"),
                    (metadata.len(), metadata.modified().ok()),
                );
            }
        }
    }
    files
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn driver_budget_uses_the_remaining_workflow_step_time() {
        use crate::goal::arguments::Inputs;
        use canonic_workflow_kit::Event;
        let source = r#"version: 1
permissions: [browser]
steps:
  - id: follow
    browser: click
    timeout_ms: 41000
    with: {element: {role: link, name: Read}}
"#;
        let loaded = crate::goal::workflow::load(
            Path::new("."),
            source.to_owned(),
            &Inputs::fixed(&[], &[]),
        )
        .unwrap();
        let mut run = loaded.start().unwrap();
        let Event::Dispatch(request) = run.poll(0).unwrap() else {
            panic!("expected a click")
        };
        let start = Instant::now();
        let deadline = start + Duration::from_millis(request.deadline_ms.unwrap());
        let now = start + Duration::from_secs(4);
        let goal = start + GOAL_TIMEOUT;
        assert_eq!(driver_budget(now, goal, deadline), Duration::from_secs(37));
        assert_eq!(
            driver_budget(now, now + Duration::from_millis(50), deadline),
            Duration::from_millis(50)
        );
        assert_eq!(driver_budget(deadline, goal, deadline), Duration::ZERO);
    }

    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn terminal_capture_keeps_workflow_and_failure_evidence() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        std::fs::create_dir_all(root.join("goals")).unwrap();
        std::fs::write(
            root.join("goals/view.yml"),
            r#"version: 1
permissions: [run, terminal]
steps:
  - {id: launch, terminal: open, with: {argv: [/bin/echo, Ready]}}
  - {id: ready, terminal: expect, with: {text: Ready}}
  - {id: picture, terminal: screenshot, with: {name: view}}
  - {id: pipe, run: [/bin/echo, Ready]}
  - {id: output, terminal: screenshot, with: {name: command, output: true}}
  - {id: missing, terminal: expect, with: {text: Missing}, timeout_ms: 300}
"#,
        )
        .unwrap();
        let report = crate::suite::run(crate::suite::Request {
            root: root.clone(),
            keep_failed: false,
            report_dir: Some(root.join("report")),
            ..Default::default()
        })
        .await
        .unwrap();
        assert_eq!(report["counts"]["failed"], 1, "{report:#}");
        for (file, source) in [
            ("view.yml/view", "emulated"),
            ("view.yml/command", "synthetic"),
            ("view.yml/failure", "emulated"),
        ] {
            let path = root.join(format!("report/evidence/goals_{file}"));
            let data = std::fs::read(path.with_extension("frame.json"))
                .unwrap_or_else(|e| panic!("{file}: {e} {report:#}"));
            let frame: Value = serde_json::from_slice(&data).unwrap();
            assert_eq!(frame["source"], source);
            assert_eq!(frame["version"], 1);
            assert_eq!(
                frame["cells"][0]["text"].as_str().unwrap().to_lowercase(),
                "r"
            );
            let png = image::open(path.with_extension("png")).unwrap();
            assert_eq!(u64::from(png.width()), frame["cols"].as_u64().unwrap() * 8);
        }
    }

    /// One counter per server process, used to distinguish reuse from replacement.
    #[cfg(unix)]
    const COUNTER: &str = r#"n=0
while IFS= read -r line; do
  id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')
  case "$line" in
    *'"initialize"'*)
      printf '{"jsonrpc":"2.0","id":%s,"result":{"protocolVersion":"2025-11-25","capabilities":{"tools":{}},"serverInfo":{"name":"acme","version":"1.0.0"}}}\n' "$id";;
    *'"tools/list"'*)
      printf '{"jsonrpc":"2.0","id":%s,"result":{"tools":[{"name":"count","inputSchema":{"type":"object"}}]}}\n' "$id";;
    *'"tools/call"'*)
      n=$((n+1))
      printf '{"jsonrpc":"2.0","id":%s,"result":{"content":[{"type":"text","text":"call %s"}]}}\n' "$id" "$n";;
  esac
done
"#;

    /// YAML names the target on every action. Starting one kind cannot
    /// replace the other, and a terminal wait never reads the MCP stream.
    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn yaml_routes_actions_to_the_named_program_while_both_are_open() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        std::fs::create_dir(root.join("goals")).unwrap();
        let source = r#"version: 1
steps:
  - id: script
    file: server.sh
    contents: SERVER_SOURCE
  - id: start
    mcp_start: [/bin/sh, server.sh]
  - id: first
    mcp: local.count
  - id: prompt
    terminal: open
    with:
      argv: [/bin/sh, -c, 'echo Ready; read a; echo "Got $a"']
  - id: again
    mcp: local.count
  - id: same_server
    assert: steps.again.result.content[0].text == 'call 2'
  - id: replace
    mcp_start: [/bin/sh, server.sh]
  - id: wait
    terminal: expect
    with: {text: Ready}
    timeout_ms: 5000
  - id: answer
    terminal: type
    with: {text: 'yes'}
  - id: send
    terminal: press
    with: {keys: [Enter]}
  - id: echo
    terminal: expect
    with: {text: Got yes}
    timeout_ms: 5000
  - id: exit
    terminal: wait_exit
    with: {code: 0}
  - id: close
    terminal: close
  - id: after
    mcp: local.count
  - id: fresh_server
    assert: steps.after.result.content[0].text == 'call 1'
"#
        .replace("SERVER_SOURCE", &json!(COUNTER).to_string());
        std::fs::write(root.join("goals/both.yml"), source).unwrap();
        let report = crate::suite::run(crate::suite::Request {
            root,
            keep_failed: false,
            ..crate::suite::Request::default()
        })
        .await
        .unwrap();
        assert_eq!(report["counts"]["passed"], 1, "{report:#}");
    }

    #[cfg(target_os = "macos")]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn unexpected_violations_fail_at_their_program_line() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let leak = root.join("leak.txt");
        std::fs::create_dir(root.join("goals")).unwrap();
        let source = format!(
            "version: 1\nsteps:\n  - id: guarded\n    run: [/bin/sh, -c, 'echo x > {}; exit 0']\n",
            leak.display()
        );
        std::fs::write(root.join("goals/guard.yml"), source).unwrap();
        let report = crate::suite::run(crate::suite::Request {
            root,
            keep_failed: false,
            ..Default::default()
        })
        .await
        .unwrap();
        let goal = &report["goals"][0];
        assert_eq!(goal["outcome"], "failed", "{report:#}");
        assert!(
            goal["failure"]["message"]
                .as_str()
                .unwrap()
                .contains("does not allow"),
            "{report:#}"
        );
        assert!(!leak.exists());
    }
}
