//! Runs one goal in its own isolated run.
//!
//! Defaults that keep goals honest: a `run` whose exit no `exit` step
//! checks must exit 0; an MCP exchange no `result error` step checks must
//! succeed; a guard violation no `violation` step names fails the goal; a
//! goal that ran every step fails on snapshot files it never used.
//!
//! Checks compare what the program really printed. Secrets are masked in
//! whatever leaves the run: results, evidence and snapshot files.

pub(crate) mod browser;
pub(crate) mod browser_session;
mod checks;
pub(crate) mod device_session;
mod mcp;
mod mobile;
mod pictures;
#[cfg(test)]
mod session_tests;
pub(super) mod workflow;

use super::arguments::Mask;
use super::syntax::{
    ExitExpectation, Goal, Review, Step, StepKind, Stream, TextCheck, WaitCondition,
};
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
/// Default bound of one `wait` step.
const WAIT_TIMEOUT: Duration = Duration::from_secs(10);
/// Output a failure reports inline.
const EVIDENCE_BYTES: usize = 8 * 1024;
/// Checked text a failure reports inline.
const ACTUAL_BYTES: usize = 2 * 1024;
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

/// A goal's status.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Status {
    Passed,
    Failed,
    Skipped,
}

/// Why a goal failed.
#[derive(Clone, Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Failure {
    pub(crate) line: usize,
    /// The heading above the step.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) section: Option<String>,
    pub(crate) step: String,
    pub(crate) message: String,
    /// The text a failed check read.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) actual: Option<String>,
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
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) skip_reason: Option<String>,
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
            skip_reason: None,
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
            let optional = [
                &mut failure.actual,
                &mut failure.diff,
                &mut failure.output,
                &mut failure.screen,
            ];
            for text in optional.into_iter().flatten() {
                mask.hide(text);
            }
        }
        for review in &mut self.reviews {
            mask.hide(&mut review.text);
        }
        if let Some(reason) = &mut self.skip_reason {
            mask.hide(reason);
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
            if let Some(actual) = &mut evidence.actual {
                mask.hide(actual);
            }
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
    /// The output of every program and a Markdown goal's MCP exchanges, in
    /// order; written as a separate file.
    #[serde(skip)]
    pub(crate) transcript: String,
    /// The text a failed check read, when the failure shows only part of it;
    /// written as a separate file.
    #[serde(skip)]
    pub(crate) actual: Option<String>,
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

/// Which program's output `stdout`, `stderr` and `exit` read.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Latest {
    None,
    Run,
    Session,
}

/// A terminal or MCP program a goal keeps open.
#[derive(Clone)]
struct Program {
    session: Arc<Session>,
    /// The goal line that started it.
    line: usize,
}

/// The goal always bounds a driver operation. A YAML step has its own absolute
/// deadline. Markdown actions have a per-operation default instead.
fn driver_budget(
    now: Instant,
    goal: Instant,
    step: Option<Instant>,
    default: Duration,
) -> Duration {
    let budget = step.map_or(default, |until| until.saturating_duration_since(now));
    goal.saturating_duration_since(now).min(budget)
}

struct Runner<'a> {
    project: &'a CliProject,
    options: &'a Options,
    goal: &'a Goal,
    /// YAML driver arguments are already values. Only Markdown expands run variables.
    markdown: bool,
    source: &'a str,
    deadline: Instant,
    step_deadline: Option<Instant>,
    context: Option<Arc<Context>>,
    /// At most one terminal and one MCP program, in the order they started.
    programs: Vec<Program>,
    /// The program steps for either kind act on: the one started or selected
    /// with `on` last.
    current: Option<Kind>,
    /// IDs of the sessions that were ended and whose evidence is kept.
    ended: std::collections::HashSet<String>,
    browsers: browser::Browsers,
    devices: mobile::Devices,
    showing: Showing,
    latest: Latest,
    last_run: Option<(usize, command::Outcome)>,
    exit_checked: bool,
    /// The last MCP exchange, which `result` steps read.
    last_result: Option<Value>,
    store: snapshot::Store,
    snapshots: SnapshotCounts,
    violations: Vec<Violation>,
    /// The goal line of the program that produced each violation.
    violation_lines: Vec<usize>,
    acknowledged: Vec<usize>,
    leftovers: Vec<crate::isolation::group::Leftover>,
    isolation: Option<Value>,
    line: usize,
    evidence: Evidence,
    baseline: Option<Fingerprint>,
}

/// Boxed so step results stay small; a failure is the rare path.
type Step0 = Result<(), Box<Failure>>;

/// Ends a goal early: failed or skipped.
enum Stop {
    Failed(Box<Failure>),
    Skipped(String),
}

impl From<Box<Failure>> for Stop {
    fn from(failure: Box<Failure>) -> Self {
        Self::Failed(failure)
    }
}

/// A goal that could not be loaded, at the line its syntax error names.
fn load_failure(error: crate::error::Error) -> Failure {
    Failure {
        line: error
            .details
            .as_ref()
            .and_then(|d| d["line"].as_u64())
            .unwrap_or(0) as usize,
        message: error.message,
        ..Failure::default()
    }
}

/// Runs the goal at `path`.
pub(crate) async fn run(project: &CliProject, path: &Path, options: &Options) -> GoalResult {
    let started = Instant::now();
    let loaded = match super::load(&project.root, path, &options.inputs) {
        Ok(goal) => goal,
        Err(error) => {
            let mut result = GoalResult::new(path, Status::Failed, Some(load_failure(error)));
            result.tags = super::tags(path).unwrap_or_default();
            return result;
        }
    };
    let super::Loaded { goal, workflow, .. } = &loaded;
    let mut result = GoalResult::new(path, Status::Passed, None);
    result.tags.clone_from(&goal.tags);
    result.reviews.clone_from(&goal.reviews);
    let timeout = goal.timeout.unwrap_or(options.timeout);
    let mut runner = Runner::new(project, path, options, &loaded, timeout);
    let mut programs = workflow::Programs::default();
    let mut outcome = match tokio::time::timeout(
        timeout,
        runner.execute(goal, workflow.as_ref(), &mut result.reviews, &mut programs),
    )
    .await
    {
        Ok(outcome) => outcome,
        Err(_) => Err(Stop::Failed(runner.failure(
            runner.line,
            format!("The goal did not finish within {} s", timeout.as_secs()),
        ))),
    };
    if matches!(outcome, Err(Stop::Failed(_))) && runner.showing == Showing::Terminal {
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
    if let Err(Stop::Failed(failure)) = &mut outcome
        && runner.showing == Showing::Page
    {
        runner.page_evidence(failure).await;
    }
    // A goal that stopped early still has its browsers, and already says why
    // it stopped.
    let _ = runner.browsers.close().await;
    let _ = runner.devices.close().await;
    runner.end_programs().await;
    match outcome {
        Ok(()) => {}
        Err(Stop::Skipped(reason)) => {
            result.status = Status::Skipped;
            result.skip_reason = Some(reason);
        }
        Err(Stop::Failed(failure)) => {
            result.status = Status::Failed;
            result.failure = Some(*failure);
        }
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
    fn new(
        project: &'a CliProject,
        path: &Path,
        options: &'a Options,
        loaded: &'a super::Loaded,
        timeout: Duration,
    ) -> Self {
        Self {
            project,
            options,
            goal: &loaded.goal,
            markdown: loaded.workflow.is_none(),
            source: &loaded.source,
            deadline: Instant::now() + timeout,
            step_deadline: None,
            context: None,
            programs: Vec::new(),
            current: None,
            ended: std::collections::HashSet::new(),
            browsers: browser::Browsers::default(),
            devices: mobile::Devices::new(crate::drivers::Device::for_project(
                &options.signing_root,
                options.signing_config.as_deref(),
            )),
            showing: Showing::Nothing,
            latest: Latest::None,
            last_run: None,
            exit_checked: true,
            last_result: None,
            store: snapshot::Store::for_goal(path, options.update_snapshots),
            snapshots: SnapshotCounts::default(),
            violations: Vec::new(),
            violation_lines: Vec::new(),
            acknowledged: Vec::new(),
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
            section: self.goal.section(line).map(str::to_owned),
            step: self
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
                if let Some((_, outcome)) = &self.last_run {
                    let mut combined = String::from_utf8_lossy(&outcome.stdout).into_owned();
                    combined.push_str(&String::from_utf8_lossy(&outcome.stderr));
                    self.goal.mask.hide(&mut combined);
                    failure.output =
                        Some(self.redact(crate::program::tail(&combined, EVIDENCE_BYTES)));
                }
            }
            Latest::Session => {
                if let Some(Program { session, .. }) = self.current_program() {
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

    fn driver_timeout(&self, default: Duration) -> Duration {
        driver_budget(Instant::now(), self.deadline, self.step_deadline, default)
    }

    fn remaining(&self) -> Duration {
        self.deadline.saturating_duration_since(Instant::now())
    }

    async fn execute(
        &mut self,
        goal: &Goal,
        workflow: Option<&super::workflow::Prepared>,
        reviews: &mut Vec<Review>,
        programs: &mut workflow::Programs,
    ) -> Result<(), Stop> {
        let (fixture, services) = self.prepare_fixtures(goal).await?;
        let context = Context::create(
            self.project.clone(),
            fixture
                .as_ref()
                .map(|(name, params)| (name.as_str(), params.as_slice())),
            services,
            self.options.binaries.clone(),
            self.options.build,
            "goal",
        )
        .await
        .map_err(|error| self.failure(self.line, setup_message(&error)))?;
        self.context = Some(context.clone());
        for file in &goal.files {
            crate::fixture::write_inline(&context.work(), &file.path, &file.contents)
                .map_err(|error| self.failure(file.line, error.message))?;
        }
        self.baseline = Some(fingerprint(&context.work()));
        let mut ran_all = true;
        for step in &goal.steps {
            self.line = step.line;
            if !step
                .conditions
                .iter()
                .all(|c| checks::holds(c, self.project))
            {
                ran_all = false;
                continue;
            }
            self.step(step).await?;
        }
        if let Some(plan) = workflow {
            ran_all = self.run_workflow(plan, reviews, programs).await?;
        }
        self.showing = Showing::Nothing;
        self.settle_exit()?;
        // Pages and apps close before programs that might be serving them.
        self.devices
            .close()
            .await
            .map_err(|e| self.failure(self.line, format!("Cannot disconnect the device: {e}")))?;
        if let Err(message) = self.browsers.close().await {
            return Err(self
                .failure(self.line, format!("The browser did not close: {message}"))
                .into());
        }
        self.end_programs().await;
        self.check_violations()?;
        if ran_all {
            let unused = self.store.unused();
            if !unused.is_empty() {
                return Err(self
                    .failure(
                        0,
                        format!(
                            "Snapshots no step uses: {}; delete them or add the steps",
                            unused.join(", ")
                        ),
                    )
                    .into());
            }
        }
        Ok(())
    }

    /// Resolves `use` steps before the run root exists: at most one tree
    /// fixture and any number of service fixtures. Leading `skip` steps end
    /// the goal before any setup.
    async fn prepare_fixtures(
        &mut self,
        goal: &Goal,
    ) -> Result<
        (
            Option<(String, Vec<(String, String)>)>,
            crate::fixture::service::Services,
        ),
        Stop,
    > {
        let mut fixture = None;
        let mut services = crate::fixture::service::Services::default();
        let mut leading = true;
        for step in &goal.steps {
            self.line = step.line;
            let holds = step
                .conditions
                .iter()
                .all(|c| checks::holds(c, self.project));
            match &step.kind {
                StepKind::Skip(reason) if leading && holds => {
                    return Err(Stop::Skipped(
                        reason.clone().unwrap_or_else(|| "skipped".into()),
                    ));
                }
                StepKind::Skip(_) => {}
                StepKind::Use { .. } if !leading => {
                    return Err(self
                        .failure(step.line, "`use` steps come before every other step")
                        .into());
                }
                StepKind::Use { .. } if !holds => {}
                StepKind::Use {
                    fixture: name,
                    parameters,
                } => {
                    let spec = self.project.config.fixtures.get(name).ok_or_else(|| {
                        self.failure(
                            step.line,
                            format!("Fixture `{name}` is not declared under cli.fixtures"),
                        )
                    })?;
                    if spec.service.is_some() {
                        // Worker scope: the suite's pool starts each service
                        // once; a per-goal start would restart it every goal.
                        services
                            .ensure_shared(&self.options.services, self.project, name)
                            .await
                            .map_err(|error| self.failure(step.line, error.message))?;
                    } else if fixture.is_some() {
                        return Err(self
                            .failure(
                                step.line,
                                "A goal uses at most one tree fixture; extend one instead",
                            )
                            .into());
                    } else {
                        fixture = Some((name.clone(), parameters.clone()));
                    }
                }
                _ => leading = false,
            }
        }
        Ok((fixture, services))
    }

    /// Fails when the last run's exit went unchecked and was not 0.
    fn settle_exit(&mut self) -> Step0 {
        if self.exit_checked {
            return Ok(());
        }
        self.exit_checked = true;
        if let Some((line, outcome)) = &self.last_run
            && (outcome.code != Some(0))
        {
            let message = format!(
                "The command ended with {}; add `exit N` or `exit nonzero` after it if that is expected",
                outcome.describe_status()
            );
            return Err(self.failure(*line, message));
        }
        Ok(())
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
                self.violation_lines.push(line);
            }
        }
    }

    fn collect_session(&mut self, Program { session, line }: &Program) {
        // A running program's findings count too: `violation` steps saved
        // from a session that was still running must match on replay.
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

    /// Fails on violations no step acknowledged, at the goal line of the
    /// program behind the first one, or else the last step that ran.
    fn check_violations(&self) -> Step0 {
        let unexpected: Vec<usize> = (0..self.violations.len())
            .filter(|index| !self.acknowledged.contains(index))
            .collect();
        let Some(&first) = unexpected.first() else {
            return Ok(());
        };
        let line = Some(self.violation_lines[first])
            .filter(|line| *line > 0)
            .unwrap_or(self.line)
            .max(1);
        let unexpected: Vec<String> = unexpected
            .iter()
            .map(|&index| {
                let v = &self.violations[index];
                format!("{} {}", v.operation, self.shown(&v.target))
            })
            .collect();
        Err(self.failure(
            line,
            format!(
                "The program tried to change what the goal does not allow: {}; add writable paths or a `violation` step",
                unexpected.join(", ")
            ),
        ))
    }

    async fn vars(&self) -> BTreeMap<String, String> {
        if !self.markdown {
            return BTreeMap::new();
        }
        let context = self.context();
        let mut vars = context.services.lock().await.env();
        vars.extend(
            context
                .env
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clone(),
        );
        vars.insert("WORK".into(), context.work().to_string_lossy().into_owned());
        vars.insert(
            "ROOT".into(),
            context.root_path.to_string_lossy().into_owned(),
        );
        vars.insert("CWD".into(), context.cwd().to_string_lossy().into_owned());
        vars
    }

    async fn expand_all(&self, words: &[String]) -> Vec<String> {
        let vars = self.vars().await;
        words.iter().map(|word| expand(word, &vars)).collect()
    }

    /// A path in the run root named by the goal.
    fn run_path(&self, line: usize, relative: &str) -> Result<PathBuf, Box<Failure>> {
        if !super::syntax::safe_relative_path(relative) {
            return Err(self.failure(
                line,
                format!("`{relative}` must be a relative path inside the run root"),
            ));
        }
        Ok(self.context().cwd().join(relative))
    }

    fn program(&self, kind: Kind) -> Option<&Program> {
        self.programs
            .iter()
            .find(|program| program.session.kind == kind)
    }

    fn current_program(&self) -> Option<&Program> {
        self.current.and_then(|kind| self.program(kind))
    }

    /// The program a step for either kind acts on.
    fn current(&self, line: usize) -> Result<Program, Box<Failure>> {
        self.current_program().cloned().ok_or_else(|| {
            self.failure(
                line,
                "This step needs a `terminal` or `mcp` program; start one first, or use `expect` to check a page",
            )
        })
    }

    /// The program a step for one kind acts on, whichever is current.
    fn session(&self, line: usize, kind: Kind) -> Result<Arc<Session>, Box<Failure>> {
        self.program(kind)
            .map(|program| program.session.clone())
            .ok_or_else(|| {
                let page = if kind == Kind::Terminal {
                    ", or use `expect` to check a page"
                } else {
                    ""
                };
                self.failure(
                    line,
                    format!(
                        "This step needs a program started with `{}`; start one first{page}",
                        kind.name()
                    ),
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

    #[expect(
        clippy::too_many_lines,
        reason = "one match dispatches every goal step"
    )]
    async fn step(&mut self, step: &Step) -> Result<(), Stop> {
        let line = step.line;
        let page = self.browsers.on_page() || self.devices.on_device();
        self.showing = match &step.kind {
            StepKind::Page(super::page::PageStep::Screenshot(_)) if !page => Showing::Nothing,
            StepKind::Page(_) => Showing::Page,
            StepKind::Click(_) | StepKind::Press(_) | StepKind::Close if page => Showing::Page,
            StepKind::Text {
                stream: Stream::Screen,
                ..
            }
            | StepKind::Type(_)
            | StepKind::Press(_)
            | StepKind::Click(_)
            | StepKind::Paste(_)
            | StepKind::Resize { .. } => Showing::Terminal,
            StepKind::Signal(_) if self.current == Some(Kind::Terminal) => Showing::Terminal,
            StepKind::Exit(_)
                if self.current == Some(Kind::Terminal) && self.latest == Latest::Session =>
            {
                Showing::Terminal
            }
            _ => Showing::Nothing,
        };
        match &step.kind {
            StepKind::Page(super::page::PageStep::Screenshot(name)) if !page => {
                let kind = match self.latest {
                    Latest::Run => Kind::Command,
                    Latest::Session if self.current == Some(Kind::Terminal) => Kind::Terminal,
                    _ => return Err(self.failure(
                        line, "Select a terminal, run a command or open a page before taking a screenshot",
                    ).into()),
                };
                self.program_picture(line, name, kind).await?;
            }
            StepKind::Page(step) => self.page_step(line, step).await?,
            StepKind::Click(element) if page => self.click_on(line, element).await?,
            StepKind::Press(keys) if page => self.press_on(line, keys).await?,
            StepKind::Close if page => self.close_page(line).await?,
            StepKind::Skip(reason) => {
                return Err(Stop::Skipped(
                    reason.clone().unwrap_or_else(|| "skipped".into()),
                ));
            }
            StepKind::Use { .. } => {}
            StepKind::Env { name, value } => {
                let value = expand(value, &self.vars().await);
                self.context()
                    .env
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .insert(name.clone(), value);
            }
            StepKind::Cd(dir) => self
                .context()
                .set_cwd(dir)
                .map_err(|error| self.failure(line, error.message))?,
            StepKind::Run { argv, stdin } => {
                let stdin = match stdin {
                    Some(file) => {
                        Some(std::fs::read(self.run_path(line, file)?).map_err(|error| {
                            self.failure(line, format!("Cannot read stdin file {file}: {error}"))
                        })?)
                    }
                    None => None,
                };
                self.run_command(line, argv, stdin).await?;
            }
            StepKind::SnapshotRun { name, argv } => {
                self.run_command(line, argv, None).await?;
                self.exit_checked = true;
                let name = name.clone().unwrap_or_else(|| {
                    let masked: Vec<String> =
                        argv.iter().map(|w| self.goal.mask.apply(w)).collect();
                    default_snapshot_name(&masked)
                });
                let (_, outcome) = self.last_run.as_ref().expect("the command ran");
                let text = format!(
                    "$ {}\n? {}\n{}\n--- stderr\n{}",
                    argv.iter()
                        .map(|w| super::syntax::quote_word(w))
                        .collect::<Vec<_>>()
                        .join(" "),
                    outcome
                        .code
                        .map_or_else(|| outcome.describe_status(), |c| c.to_string()),
                    String::from_utf8_lossy(&outcome.stdout).trim_end(),
                    String::from_utf8_lossy(&outcome.stderr).trim_end(),
                );
                self.snapshot(line, &name, &text)?;
            }
            StepKind::Exit(expectation) => {
                self.exit_checked = true;
                let (code, status) = match self.latest {
                    Latest::Run => {
                        let (_, outcome) = self.last_run.as_ref().expect("a run is latest");
                        (outcome.code, outcome.describe_status())
                    }
                    Latest::Session => {
                        let session = self.current(line)?.session;
                        let exit = session.shared.lock().exit.clone();
                        match exit {
                            Some(exit) => (exit.code, exit.describe_status()),
                            None => {
                                return Err(self
                                    .failure(
                                        line,
                                        "The program is still running; `wait exit` first",
                                    )
                                    .into());
                            }
                        }
                    }
                    Latest::None => {
                        return Err(self
                            .failure(line, "`exit` needs a program that ran before it")
                            .into());
                    }
                };
                let passed = match expectation {
                    ExitExpectation::Code(want) => code == Some(*want),
                    ExitExpectation::Nonzero => code != Some(0),
                };
                if !passed {
                    let want = match expectation {
                        ExitExpectation::Code(want) => format!("exit code {want}"),
                        ExitExpectation::Nonzero => "a failure".into(),
                    };
                    return Err(self
                        .failure(line, format!("Expected {want}, got {status}"))
                        .into());
                }
            }
            StepKind::Text { stream, check } => {
                self.text_step(line, step.negated, stream, check)?
            }
            StepKind::Tree { actual, expected } => {
                let actual_dir = self.run_path(line, actual)?;
                let expected_dir = self.expected_path(line, expected)?;
                let read = |dir: &Path| {
                    checks::tree(dir).map_err(|error| {
                        self.failure(line, format!("Cannot read {}: {error}", dir.display()))
                    })
                };
                let differences =
                    checks::compare_trees(&read(&actual_dir)?, &read(&expected_dir)?, |t| {
                        self.redact(t)
                    });
                if !differences.is_empty() {
                    return Err(self
                        .failure(
                            line,
                            format!("The trees differ: {}", differences.join(", ")),
                        )
                        .into());
                }
            }
            StepKind::Json {
                stream,
                pointer,
                expected,
            } => {
                let text = self.stream_text(line, stream)?.ok_or_else(|| {
                    self.failure(line, format!("{} does not exist", stream_name(stream)))
                })?;
                let at = |text: &str| checks::json_at(text, pointer);
                let value =
                    at(&text).map_err(|message| self.check_failure(line, message, &text))?;
                // Like text checks, either the real value or its placeholder
                // passes.
                if value != *expected && at(&self.redact(&text)).as_ref() != Ok(expected) {
                    let value = at(&self.shown(&text)).unwrap_or(value);
                    let message = format!("Expected {expected} at `{pointer}`, got {value}");
                    return Err(self.check_failure(line, message, &text).into());
                }
            }
            StepKind::ViolationsNone => {
                self.gather_live_violations();
                if !self.violations.is_empty() {
                    let list: Vec<String> = self
                        .violations
                        .iter()
                        .map(|v| format!("{} {}", v.operation, self.shown(&v.target)))
                        .collect();
                    return Err(self
                        .failure(line, format!("Violations: {}", list.join(", ")))
                        .into());
                }
            }
            StepKind::Violation { operation, target } => {
                self.gather_live_violations();
                let matching: Vec<usize> = self
                    .violations
                    .iter()
                    .enumerate()
                    .filter(|(_, v)| {
                        // Recorded goals name the redacted target; written
                        // goals may name the real path.
                        v.operation == *operation
                            && (self.redact(&v.target).contains(target.as_str())
                                || v.target.contains(target.as_str()))
                    })
                    .map(|(index, _)| index)
                    .collect();
                if matching.is_empty() != step.negated {
                    let message = if step.negated {
                        format!("Found a {operation} violation for {target}")
                    } else {
                        format!(
                            "No {operation} violation for {target}; the guard reported {}",
                            self.violations.len()
                        )
                    };
                    return Err(self.failure(line, message).into());
                }
                self.acknowledged.extend(matching);
            }
            StepKind::LeftoversNone => {
                let leftovers = match self.latest {
                    Latest::Run => self
                        .last_run
                        .as_ref()
                        .map(|(_, o)| o.leftovers.clone())
                        .unwrap_or_default(),
                    _ => self.leftovers.clone(),
                };
                if !leftovers.is_empty() {
                    let list: Vec<String> = leftovers
                        .iter()
                        .map(|l| format!("{} ({})", l.command, l.pid))
                        .collect();
                    return Err(self
                        .failure(
                            line,
                            format!("Processes outlived the program: {}", list.join(", ")),
                        )
                        .into());
                }
            }
            StepKind::Terminal { cols, rows, argv } => {
                let size = cols.zip(*rows);
                let argv = self.expand_all(argv).await;
                self.start(
                    line,
                    Kind::Terminal,
                    Launch {
                        argv,
                        size,
                        ..Launch::default()
                    },
                )
                .await?;
            }
            StepKind::Mcp { argv, url } => {
                let vars = self.vars().await;
                let launch = Launch {
                    argv: argv.iter().map(|w| expand(w, &vars)).collect(),
                    url: url.as_ref().map(|u| expand(u, &vars)),
                    ..Launch::default()
                };
                self.start(line, Kind::Mcp, launch).await?;
            }
            StepKind::Wait { condition, within } => self.wait(line, condition, *within).await?,
            StepKind::Type(text) => {
                self.act(line, Kind::Terminal, json!({"action":"type","text":text}))
                    .await?;
            }
            StepKind::Paste(text) => {
                self.act(line, Kind::Terminal, json!({"action":"paste","text":text}))
                    .await?;
            }
            StepKind::Press(keys) => {
                self.act(line, Kind::Terminal, json!({"action":"press","keys":keys}))
                    .await?;
            }
            StepKind::Resize { cols, rows } => {
                self.act(
                    line,
                    Kind::Terminal,
                    json!({"action":"resize","cols":cols,"rows":rows}),
                )
                .await?;
            }
            StepKind::Signal(signal) => {
                let kind = self.current(line)?.session.kind;
                self.act(line, kind, json!({"action":"signal","signal":signal}))
                    .await?;
            }
            StepKind::Click(element) => {
                let Some((text, nth)) = element.plain() else {
                    return Err(self
                        .failure(
                            line,
                            "A terminal finds text only; name the text, or `open` a page first",
                        )
                        .into());
                };
                self.act(
                    line,
                    Kind::Terminal,
                    json!({"action":"click","text":text,"nth":nth}),
                )
                .await?;
            }
            StepKind::Close => {
                let program = self.current(line)?;
                self.end_session(&program).await;
            }
            StepKind::McpList { what, snapshot } => {
                self.exchange(
                    line,
                    json!({"action":"mcp_list","what":what}),
                    snapshot.as_deref(),
                )
                .await?;
            }
            StepKind::McpCall {
                tool,
                arguments,
                snapshot,
            } => {
                self.exchange(
                    line,
                    json!({"action":"mcp_call","tool":tool,"arguments":arguments}),
                    snapshot.as_deref(),
                )
                .await?;
            }
            StepKind::McpRequest {
                method,
                params,
                snapshot,
            } => {
                self.exchange(
                    line,
                    json!({"action":"mcp_request","method":method,"params":params}),
                    snapshot.as_deref(),
                )
                .await?;
            }
            StepKind::ResultError(class) => {
                let Some(result) = &self.last_result else {
                    return Err(self
                        .failure(line, "`result error` needs an MCP call before it")
                        .into());
                };
                let actual = result["errorClass"].as_str();
                let failed =
                    result["ok"] != true && class.as_deref().is_none_or(|c| actual == Some(c));
                if failed == step.negated {
                    let want = class
                        .as_deref()
                        .map_or_else(|| "an error".to_owned(), |c| format!("a {c} error"));
                    let message = if step.negated {
                        format!("Expected no {want}, got {}", actual.unwrap_or("success"))
                    } else {
                        format!(
                            "Expected {want}, got {}",
                            actual.map_or_else(|| "success".to_owned(), |c| format!("a {c} error"))
                        )
                    };
                    let reply = mcp::reply_text(result);
                    return Err(self.check_failure(line, message, &reply).into());
                }
            }
            StepKind::Answer { action, content } => self.answer(line, action, content).await?,
        }
        Ok(())
    }

    /// Violations of live programs, which settle only when they end.
    fn gather_live_violations(&mut self) {
        for program in self.programs.clone() {
            self.collect_session(&program);
        }
    }

    fn expected_path(&self, line: usize, relative: &str) -> Result<PathBuf, Box<Failure>> {
        let in_cwd = self.run_path(line, relative)?;
        if in_cwd.exists() {
            return Ok(in_cwd);
        }
        // Inline files land in the work directory, whatever `cd` did since.
        Ok(self.context().work().join(relative))
    }

    async fn run_command(&mut self, line: usize, argv: &[String], stdin: Option<Vec<u8>>) -> Step0 {
        self.settle_exit()?;
        let argv = self.expand_all(argv).await;
        let prepared = self.prepare_command(line, &argv, BTreeMap::new()).await?;
        let outcome = command::run_once(prepared, stdin, self.remaining())
            .await
            .map_err(|error| self.failure(line, error.message))?;
        self.finish_command(line, &argv, outcome)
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
                .map(|w| super::syntax::quote_word(w))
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
        self.last_run = Some((line, outcome));
        self.latest = Latest::Run;
        self.exit_checked = false;
        if timed_out {
            self.exit_checked = true;
            return Err(self.failure(line, "The command did not finish before the goal's timeout"));
        }
        Ok(())
    }

    async fn start(&mut self, line: usize, kind: Kind, launch: Launch) -> Step0 {
        self.settle_exit()?;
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
        self.select_program(kind);
        Ok(())
    }

    /// Makes the open program of `kind` the one steps act on and read.
    fn select_program(&mut self, kind: Kind) {
        self.current = Some(kind);
        self.browsers.select_program();
        self.devices.deselect();
        self.latest = Latest::Session;
    }

    async fn wait(
        &mut self,
        line: usize,
        condition: &WaitCondition,
        within: Option<Duration>,
    ) -> Step0 {
        let session = match condition {
            WaitCondition::Notification(_) => self.session(line, Kind::Mcp)?,
            _ => self.current(line)?.session,
        };
        if session.kind == Kind::Terminal {
            self.showing = Showing::Terminal;
        }
        self.wait_for(line, &session, condition, within).await
    }

    async fn wait_for(
        &self,
        line: usize,
        session: &Session,
        condition: &WaitCondition,
        within: Option<Duration>,
    ) -> Step0 {
        let wait = match condition {
            WaitCondition::Text(text) => WaitFor::Text(text.clone()),
            WaitCondition::Regex(pattern) => WaitFor::Regex(
                regex::Regex::new(pattern)
                    .map_err(|error| self.failure(line, error.to_string()))?,
            ),
            WaitCondition::Idle(idle) => WaitFor::Idle(*idle),
            WaitCondition::Exit(code) => WaitFor::Exit(*code),
            WaitCondition::Notification(method) => WaitFor::Message(method.clone()),
        };
        let timeout = within.unwrap_or(WAIT_TIMEOUT).min(self.remaining());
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

    /// The text a stream holds as the program wrote it, or None for a
    /// missing file.
    fn stream_text(&self, line: usize, stream: &Stream) -> Result<Option<String>, Box<Failure>> {
        let text = match (stream, self.latest) {
            (Stream::File(path), _) => {
                let path = self.run_path(line, path)?;
                return Ok(std::fs::read(&path)
                    .ok()
                    .map(|bytes| String::from_utf8_lossy(&bytes).into_owned()));
            }
            (Stream::Screen, _) => self
                .session(line, Kind::Terminal)?
                .screen_text()
                .unwrap_or_default(),
            (Stream::Result, _) => self
                .last_result
                .as_ref()
                .map(mcp::reply_text)
                .ok_or_else(|| self.failure(line, "`result` needs an MCP call before it"))?,
            (_, Latest::Run) => {
                let (_, outcome) = self.last_run.as_ref().expect("a run is latest");
                output_stream(stream, &outcome.stdout, &outcome.stderr)
            }
            (_, Latest::Session) => {
                let session = self.current(line)?.session;
                let state = session.shared.lock();
                output_stream(stream, &state.transcript.stdout, &state.transcript.stderr)
            }
            (_, Latest::None) => {
                return Err(self.failure(line, "Run a program before asserting on its output"));
            }
        };
        Ok(Some(text))
    }

    fn text_step(
        &mut self,
        line: usize,
        negated: bool,
        stream: &Stream,
        check: &TextCheck,
    ) -> Step0 {
        let what = stream_name(stream);
        let actual = self.stream_text(line, stream)?;
        if let TextCheck::Snapshot(name) = check {
            if negated {
                return Err(self.failure(line, "A snapshot cannot be negated"));
            }
            let actual =
                actual.ok_or_else(|| self.failure(line, format!("{what} does not exist")))?;
            return self.snapshot(line, name, &actual);
        }
        let read_expected = |name: &str| {
            self.expected_path(line, name)
                .ok()
                .and_then(|path| std::fs::read_to_string(path).ok())
        };
        let actual = actual.map(|raw| checks::Actual {
            redacted: self.redact(&raw),
            raw,
        });
        let checked = checks::text(check, &what, actual.as_ref(), read_expected);
        if checked.passed == negated {
            let message = if negated {
                format!("Expected the opposite: {}", invert(&checked.message))
            } else {
                checked.message
            };
            let mut failure = match (check, &actual) {
                (
                    TextCheck::Contains(_) | TextCheck::Matches(_) | TextCheck::Empty,
                    Some(actual),
                ) => self.check_failure(line, message, &actual.raw),
                _ => self.failure(line, message),
            };
            // A diff splits lines, so secrets are masked before it is made.
            failure.diff = checked.expected.zip(actual).map(|(expected, actual)| {
                snapshot::diff(&self.goal.mask.apply(&expected), &self.shown(&actual.raw))
            });
            return Err(failure);
        }
        Ok(())
    }

    /// The failure of a check that read `raw`, which it shows. A long text is
    /// also kept as evidence.
    fn check_failure(&mut self, line: usize, message: String, raw: &str) -> Box<Failure> {
        let mut failure = self.failure(line, message);
        // Shortened last, so a cut never leaves part of a secret.
        let mut text = self.shown(raw);
        let more = format!(
            "; a report directory keeps more in {}",
            crate::suite::report::ACTUAL_FILE
        );
        failure.actual = Some(excerpt(&text, ACTUAL_BYTES, &more));
        if text.len() > ACTUAL_BYTES {
            text.truncate(text.floor_char_boundary(TRANSCRIPT_BYTES));
            self.evidence.actual = Some(text);
        }
        failure
    }
}

/// The start and end of `text` when it is longer than `limit` bytes. `more`
/// follows the count of bytes left out, to say where they are.
fn excerpt(text: &str, limit: usize, more: &str) -> String {
    if text.len() <= limit {
        return text.to_owned();
    }
    let start = &text[..text.floor_char_boundary(limit / 2)];
    let end = crate::program::tail(text, limit / 2);
    let omitted = text.len() - start.len() - end.len();
    format!("{start}\n[… {omitted} bytes left out{more} …]\n{end}")
}

/// What a failure calls the text of `stream`.
fn stream_name(stream: &Stream) -> String {
    match stream {
        Stream::Stdout => "stdout".to_owned(),
        Stream::Stderr => "stderr".to_owned(),
        Stream::Output => "output".to_owned(),
        Stream::Screen => "the screen".to_owned(),
        Stream::Result => "the result".to_owned(),
        Stream::File(path) => format!("file {path}"),
    }
}

/// `stdout`, `stderr` or both, for an output stream.
fn output_stream(stream: &Stream, stdout: &[u8], stderr: &[u8]) -> String {
    let (stdout, stderr) = (
        String::from_utf8_lossy(stdout),
        String::from_utf8_lossy(stderr),
    );
    match stream {
        Stream::Stdout => stdout.into_owned(),
        Stream::Stderr => stderr.into_owned(),
        _ => stdout.into_owned() + &stderr,
    }
}

fn invert(message: &str) -> String {
    message
        .replace(" does not ", " does ")
        .replace(" is not ", " is ")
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

/// Replaces `${NAME}` with run variables; unknown names stay as written.
fn expand(word: &str, vars: &BTreeMap<String, String>) -> String {
    let mut out = String::new();
    let mut rest = word;
    while let Some(start) = rest.find("${") {
        out.push_str(&rest[..start]);
        let after = &rest[start + 2..];
        match after.find('}') {
            Some(end) if vars.contains_key(&after[..end]) => {
                out.push_str(&vars[&after[..end]]);
                rest = &after[end + 1..];
            }
            _ => {
                out.push_str("${");
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out
}

fn default_snapshot_name(argv: &[String]) -> String {
    let name: String = argv
        .iter()
        .flat_map(|word| word.chars().chain(std::iter::once('-')))
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' {
                c
            } else {
                '-'
            }
        })
        .collect();
    let mut name = name
        .split('-')
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join("-");
    name.truncate(80);
    if name.is_empty() {
        "command".into()
    } else {
        name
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
        let plan = loaded.workflow.unwrap();
        let mut run = plan.start().unwrap();
        let Event::Dispatch(request) = run.poll(0).unwrap() else {
            panic!("expected a click")
        };
        let start = Instant::now();
        let deadline = start + Duration::from_millis(request.deadline_ms.unwrap());
        let now = start + Duration::from_secs(4);
        let goal = start + GOAL_TIMEOUT;
        let default = Duration::from_secs(10);
        assert_eq!(
            driver_budget(now, goal, Some(deadline), default),
            Duration::from_secs(37)
        );
        assert_eq!(driver_budget(now, goal, None, default), default);
        assert_eq!(
            driver_budget(
                now,
                now + Duration::from_millis(50),
                Some(deadline),
                default
            ),
            Duration::from_millis(50)
        );
        assert_eq!(
            driver_budget(deadline, goal, Some(deadline), default),
            Duration::ZERO
        );
    }

    #[test]
    fn expands_known_variables() {
        let mut vars = BTreeMap::new();
        vars.insert("WORK".to_owned(), "/w".to_owned());
        assert_eq!(
            expand("${WORK}/a ${OTHER} ${WORK", &vars),
            "/w/a ${OTHER} ${WORK"
        );
    }

    #[test]
    fn names_snapshots_from_commands() {
        assert_eq!(
            default_snapshot_name(&["acme".into(), "--help".into()]),
            "acme-help"
        );
        assert_eq!(default_snapshot_name(&["--".into()]), "command");
    }

    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn terminal_capture_keeps_markdown_workflow_and_failure_evidence() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        std::fs::create_dir_all(root.join("goals")).unwrap();
        let steps = "terminal --size 40x10 /bin/sh -c 'echo Ready; read input'\nwait text Ready\nscreenshot selected\nscreen contains Missing\n";
        std::fs::write(root.join("goals/terminal.md"), crate::goal::document(steps)).unwrap();
        std::fs::write(
            root.join("goals/pipe.md"),
            crate::goal::document("run /bin/echo ready\nscreenshot output\n"),
        )
        .unwrap();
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
        std::fs::write(root.join("goals/mixed.md"), crate::goal::document("terminal /bin/echo Ready\nwait text Ready\nrun /bin/echo Other\nwait text Missing within 100ms\n")).unwrap();
        let report = crate::suite::run(crate::suite::Request {
            root: root.clone(),
            keep_failed: false,
            report_dir: Some(root.join("report")),
            ..Default::default()
        })
        .await
        .unwrap();
        assert_eq!(report["counts"]["failed"], 3, "{report:#}");
        for (file, source) in [
            ("mixed.md/failure", "emulated"),
            ("terminal.md/selected", "emulated"),
            ("terminal.md/failure", "emulated"),
            ("view.yml/view", "emulated"),
            ("view.yml/command", "synthetic"),
            ("view.yml/failure", "emulated"),
            ("pipe.md/output", "synthetic"),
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

    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn page_elements_need_a_page() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        std::fs::create_dir_all(root.join("goals")).unwrap();
        for (name, steps) in [
            ("role.md", "click button Save\n"),
            ("text.md", "expect text Save\n"),
        ] {
            let steps =
                format!("terminal /bin/sh -c 'echo Save; sleep 30'\nwait text Save\n{steps}");
            std::fs::write(root.join("goals").join(name), crate::goal::document(&steps)).unwrap();
        }
        let report = crate::suite::run(crate::suite::Request {
            root,
            keep_failed: false,
            ..crate::suite::Request::default()
        })
        .await
        .unwrap();
        let goals = report["goals"].as_array().unwrap();
        assert_eq!(goals.len(), 2, "{report:#}");
        for goal in goals {
            assert_eq!(goal["outcome"], "failed", "{report:#}");
            let message = goal["failure"]["message"].as_str().unwrap();
            assert!(message.contains("`open`"), "{message}");
        }
    }

    /// An MCP server whose `count` tool says how often this process was called.
    /// `fail` is a tool error, `echo` returns the message it received and
    /// `ask` the answer to an elicitation.
    #[cfg(unix)]
    const COUNTER: &str = r#"n=0
while IFS= read -r line; do
  id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')
  case "$line" in
    *'"initialize"'*)
      printf '{"jsonrpc":"2.0","id":%s,"result":{"protocolVersion":"2025-11-25","capabilities":{"tools":{}},"serverInfo":{"name":"acme","version":"1.0.0"}}}\n' "$id";;
    *'"tools/list"'*)
      printf '{"jsonrpc":"2.0","id":%s,"result":{"tools":[{"name":"count","inputSchema":{"type":"object"}}]}}\n' "$id";;
    *'"name":"fail"'*)
      printf '{"jsonrpc":"2.0","id":%s,"result":{"isError":true,"content":[{"type":"text","text":"name is required"}]}}\n' "$id";;
    *'"name":"ask"'*)
      printf '{"jsonrpc":"2.0","id":900,"method":"elicitation/create","params":{"message":"Where?"}}\n'
      IFS= read -r line
      printf '{"jsonrpc":"2.0","id":%s,"result":{"content":[],"structuredContent":%s}}\n' "$id" "$line";;
    *'"name":"echo"'*|*'"acme/echo"'*)
      printf '{"jsonrpc":"2.0","id":%s,"result":{"content":[],"structuredContent":%s}}\n' "$id" "$line";;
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

    /// Runs goals named with their steps; each has the counter server.
    #[cfg(unix)]
    async fn run_goals(root: &Path, goals: &[(&str, &str)]) -> Value {
        std::fs::create_dir_all(root.join("goals")).unwrap();
        for (name, steps) in goals {
            let goal = format!(
                "{}\n```sh file=server.sh\n{COUNTER}```\n",
                crate::goal::document(steps)
            );
            std::fs::write(root.join("goals").join(name), goal).unwrap();
        }
        crate::suite::run(crate::suite::Request {
            root: root.to_owned(),
            report_dir: Some(root.join("report")),
            keep_failed: false,
            ..crate::suite::Request::default()
        })
        .await
        .unwrap()
    }

    /// Starting a terminal leaves the MCP session open, and each step reaches
    /// the program it is for. A second program of one kind replaces the first.
    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_terminal_and_an_mcp_server_stay_open_together() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let report = run_goals(
            &root,
            &[
                (
                    "both.md",
                    r#"mcp /bin/sh server.sh
call count
terminal /bin/sh -c 'printf "Approve? "; read a; echo "Got $a"; exit 3'
wait text Approve?
call count
result contains 'call 2'
on mcp
type yes
press Enter
on terminal
wait text 'Got yes'
wait exit 3
exit 3
on mcp
call count
result contains 'call 3'
mcp /bin/sh server.sh
call count
result contains 'call 1'
screen contains 'Got yes'
"#,
                ),
                (
                    "closed.md",
                    "terminal /bin/sh -c 'echo once; cat'\nwait text once\nclose\nscreen contains once\nscreen contains twice\n",
                ),
                ("missing.md", "mcp /bin/sh server.sh\nscreen contains x\n"),
                (
                    "other-close.md",
                    "terminal /bin/sh -c 'read a; echo \"Got $a\"; exec cat'\nmcp /bin/sh server.sh\nclose\ntype yes\npress Enter\non terminal\nwait text 'Got yes'\nmcp /bin/sh server.sh\non terminal\nsignal TERM\nwait exit\nexit nonzero\ncall count\nresult contains 'call 1'\n",
                ),
                (
                    "unchecked.md",
                    "terminal /bin/sh -c cat\nrun /bin/sh -c 'exit 3'\non terminal\n",
                ),
            ],
        )
        .await;
        assert_eq!(report["goals"][0]["outcome"], "passed", "{report:#}");
        // A closed terminal can still be checked, and leaves one recording.
        assert_eq!(report["goals"][1]["failure"]["line"], 6, "{report:#}");
        let evidence = root.join("report/evidence/goals_closed.md");
        assert!(evidence.join("terminal-1.cast").exists());
        assert!(!evidence.join("terminal-2.cast").exists());
        let message = report["goals"][2]["failure"]["message"].as_str().unwrap();
        assert!(message.contains("`terminal`"), "{message}");
        // `close` ends the current program only.
        assert_eq!(report["goals"][3]["outcome"], "passed", "{report:#}");
        // Selecting a program doesn't hide a command that failed before it.
        assert_eq!(report["goals"][4]["failure"]["line"], 3, "{report:#}");
    }

    /// A failed text check shows what it read, whichever output that was, and
    /// a long text is kept whole as evidence.
    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn failed_text_checks_show_what_they_read() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let report = run_goals(
            &root,
            &[
                (
                    "a-result.md",
                    "mcp /bin/sh server.sh\ncall count\nresult contains 'call 9'\n",
                ),
                (
                    "b-negated.md",
                    "run /bin/sh -c 'echo bad >&2'\n! stderr matches '^b'\n",
                ),
                (
                    "c-file.md",
                    "run /bin/sh -c 'echo data > a.txt'\nfile a.txt matches '^x'\n",
                ),
                (
                    "d-long.md",
                    "run /bin/sh -c 'echo first; i=0; while [ $i -lt 1000 ]; do echo middle; i=$((i+1)); done; echo last'\nstdout contains never\n",
                ),
                (
                    "e-missing.md",
                    "run /bin/echo x\njson file:missing.json /a == '1'\n",
                ),
            ],
        )
        .await;
        let failure = |index: usize| &report["goals"][index]["failure"];
        let actual = |index: usize| {
            failure(index)["actual"]
                .as_str()
                .unwrap_or_else(|| panic!("{report:#}"))
        };
        assert!(actual(0).contains("call 1"), "{report:#}");
        assert_eq!(actual(1), "bad\n");
        assert_eq!(actual(2), "data\n");
        assert!(failure(2).get("actualPath").is_none(), "{report:#}");
        let long = actual(3);
        assert!(long.len() < ACTUAL_BYTES + 200, "{}", long.len());
        assert!(
            long.starts_with("first\n") && long.ends_with("last\n"),
            "{long}"
        );
        let whole = std::fs::read_to_string(failure(3)["actualPath"].as_str().unwrap()).unwrap();
        assert_eq!(whole.lines().count(), 1002);
        // A missing file has no text to show.
        assert_eq!(failure(4)["message"], "file missing.json does not exist");
        assert!(failure(4).get("actual").is_none(), "{report:#}");
        let junit = std::fs::read_to_string(root.join("report/junit.xml")).unwrap();
        assert!(junit.contains("call 1"), "{junit}");
    }

    /// Everything a goal sends an MCP server has its run variables replaced.
    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn mcp_steps_send_run_variables() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let steps = r#"env ACME_DIR=data
mcp /bin/sh server.sh
call echo '{"path":"${WORK}/${ACME_DIR}","unknown":"${OTHER}"}'
json result /structuredContent/params/arguments/path == '"[CWD]/data"'
json result /structuredContent/params/arguments/unknown == '"${OTHER}"'
request acme/echo '{"paths":["${WORK}/data"]}'
json result /structuredContent/params/paths/0 == '"[CWD]/data"'
answer accept '{"path":"${WORK}/data"}'
call ask
json result /structuredContent/result/content/path == '"[CWD]/data"'
"#;
        let report = run_goals(&root, &[("variables.md", steps)]).await;
        assert_eq!(report["goals"][0]["outcome"], "passed", "{report:#}");
    }

    /// An MCP error the goal doesn't expect fails at its call, whatever the
    /// steps after it check. An expected one can be checked before or after
    /// `result error`.
    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn later_checks_never_hide_an_mcp_error() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let unexpected = [
            "json result /structuredContent/name == '\"Ada\"'\n",
            "result contains 'name is required'\n",
            "result snapshot reply\n",
            "file missing.txt exists\n",
            "! result error\n",
            // Neither step checks this call.
            "result contains Ada\n[!unix] result error tool\n",
            "result contains Ada\ncall fail\nresult error tool\n",
        ];
        let expected = [
            "result contains 'name is required'\nresult error tool\n",
            "result error tool\njson result /message == '\"name is required\"'\n",
            "! result error timeout\n",
        ];
        let goals: Vec<(String, String)> = unexpected
            .iter()
            .chain(&expected)
            .enumerate()
            .map(|(index, checks)| {
                let steps = format!("mcp /bin/sh server.sh\ncall fail\n{checks}");
                (format!("{index}.md"), steps)
            })
            .collect();
        let goals: Vec<(&str, &str)> = goals
            .iter()
            .map(|(name, steps)| (name.as_str(), steps.as_str()))
            .collect();
        let report = run_goals(&root, &goals).await;
        for index in 0..unexpected.len() {
            let failure = &report["goals"][index]["failure"];
            assert_eq!(failure["line"], 3, "{index}: {report:#}");
            let message = failure["message"].as_str().unwrap();
            assert!(message.contains("name is required"), "{index}: {message}");
        }
        for index in unexpected.len()..goals.len() {
            assert_eq!(report["goals"][index]["outcome"], "passed", "{report:#}");
        }
        assert!(!root.join("goals/snapshots").exists(), "{report:#}");
    }

    /// A failed check of an MCP reply shows the reply, and the transcript has
    /// every exchange.
    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn failed_result_checks_show_the_reply() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let goals = [
            (
                "a-missing.md",
                "mcp /bin/sh server.sh\ncall count\ncall count\njson result /name == '1'\n",
                "call 2",
            ),
            (
                "b-different.md",
                "mcp /bin/sh server.sh\ncall count\ncall count\njson result /content/0/text == '\"call 9\"'\n",
                "call 2",
            ),
            (
                "c-success.md",
                "mcp /bin/sh server.sh\ncall count\ncall count\nresult error\n",
                "call 2",
            ),
            (
                "d-error.md",
                "mcp /bin/sh server.sh\ncall count\ncall fail\nresult contains Ada\nresult error tool\n",
                "name is required",
            ),
        ];
        let report = run_goals(&root, &goals.map(|(name, steps, _)| (name, steps))).await;
        for (index, (name, _, reply)) in goals.into_iter().enumerate() {
            let failure = &report["goals"][index]["failure"];
            assert_eq!(failure["line"], 5, "{name}: {report:#}");
            let actual = failure["actual"].as_str().unwrap();
            assert!(actual.contains(reply), "{name}: {actual}");
            let evidence = root.join(format!("report/evidence/goals_{name}"));
            let transcript = std::fs::read_to_string(evidence.join("transcript.txt")).unwrap();
            for text in ["\"tool\":\"count\"", "call 1", "? ok", reply] {
                assert!(transcript.contains(text), "{name}: {transcript}");
            }
        }
    }

    #[test]
    fn excerpts_keep_whole_characters() {
        assert_eq!(excerpt("short", 5, ""), "short");
        let cut = excerpt(&"é".repeat(10), 6, "");
        assert!(cut.starts_with("é\n[… 16 bytes"), "{cut}");
        assert!(cut.ends_with("…]\né"), "{cut}");
    }

    /// An unacknowledged violation fails at the line of the program that
    /// caused it, never at line 0, so reports can annotate it. Only macOS
    /// reports guard findings.
    #[cfg(target_os = "macos")]
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn unexpected_violations_fail_at_their_program_line() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let goals = root.join("goals");
        std::fs::create_dir_all(&goals).unwrap();
        let write = |name: &str, steps: String| {
            std::fs::write(goals.join(name), crate::goal::document(&steps)).unwrap();
        };
        let leak = root.join("leak.txt");
        write(
            "leak.md",
            format!(
                "[!guard] skip 'no write guard'\nenv ACME=1\nrun /bin/sh -c 'echo x > {}'\nexit nonzero\nrun /bin/echo done\n",
                leak.display()
            ),
        );
        // The real path also acknowledges the finding.
        write(
            "named.md",
            format!(
                "[!guard] skip 'no write guard'\nrun /bin/sh -c 'echo x > {0}'\nexit nonzero\nviolation write {0}\n",
                leak.display()
            ),
        );
        // A finding of a program that is still running counts as well.
        let live = root.join("live.txt");
        write(
            "live.md",
            format!(
                "[!guard] skip 'no write guard'\nterminal /bin/sh -c 'echo x > {}; echo done; sleep 30'\nwait text done\nwait idle 3s\nviolation write live.txt\n",
                live.display()
            ),
        );
        let report = crate::suite::run(crate::suite::Request {
            root: root.clone(),
            keep_failed: false,
            ..crate::suite::Request::default()
        })
        .await
        .unwrap();
        let goal = |name: &str| {
            report["goals"]
                .as_array()
                .unwrap()
                .iter()
                .find(|g| g["goal"] == format!("goals/{name}"))
                .unwrap()
                .clone()
        };
        let named = goal("named.md");
        let running = goal("live.md");
        let goal = &goal("leak.md");
        if goal["outcome"] == "skipped" {
            return;
        }
        assert_eq!(named["outcome"], "passed", "{report:#}");
        assert_eq!(running["outcome"], "passed", "{report:#}");
        assert_eq!(goal["outcome"], "failed", "{report:#}");
        assert_eq!(goal["failure"]["line"], 4, "{report:#}");
        assert!(
            goal["failure"]["step"]
                .as_str()
                .unwrap()
                .starts_with("run /bin/sh"),
            "{report:#}"
        );
        assert!(!leak.exists());
    }
}
