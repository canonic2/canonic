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
mod checks;
mod mobile;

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
            let optional = [&mut failure.diff, &mut failure.output, &mut failure.screen];
            for text in optional.into_iter().flatten() {
                mask.hide(text);
            }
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
    /// The output of every program, in order; written as a separate file.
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

/// Which program's output `stdout`, `stderr` and `exit` read.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Latest {
    None,
    Run,
    Session,
}

struct Runner<'a> {
    project: &'a CliProject,
    options: &'a Options,
    goal: &'a Goal,
    source: Vec<String>,
    deadline: Instant,
    context: Option<Arc<Context>>,
    session: Option<Arc<Session>>,
    browsers: browser::Browsers,
    devices: mobile::Devices,
    /// Whether the step that is running uses a page.
    using_page: bool,
    latest: Latest,
    last_run: Option<(usize, command::Outcome)>,
    exit_checked: bool,
    last_result: Option<(usize, Value)>,
    result_checked: bool,
    store: snapshot::Store,
    snapshots: SnapshotCounts,
    violations: Vec<Violation>,
    /// The goal line of the program that produced each violation.
    violation_lines: Vec<usize>,
    acknowledged: Vec<usize>,
    leftovers: Vec<crate::isolation::group::Leftover>,
    isolation: Option<Value>,
    /// The goal line that started the live session.
    session_line: usize,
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
    let goal = match super::load(path, &options.inputs) {
        Ok(goal) => goal,
        Err(error) => {
            let mut result = GoalResult::new(path, Status::Failed, Some(load_failure(error)));
            result.tags = super::tags(path).unwrap_or_default();
            return result;
        }
    };
    let mut result = GoalResult::new(path, Status::Passed, None);
    result.tags.clone_from(&goal.tags);
    result.reviews.clone_from(&goal.reviews);
    let timeout = goal.timeout.unwrap_or(options.timeout);
    let mut runner = Runner {
        project,
        options,
        goal: &goal,
        source: std::fs::read_to_string(path)
            .unwrap_or_default()
            .lines()
            .map(str::to_owned)
            .collect(),
        deadline: Instant::now() + timeout,
        context: None,
        session: None,
        browsers: browser::Browsers::default(),
        devices: mobile::Devices::in_project(
            &options.signing_root,
            options.signing_config.as_deref(),
        ),
        using_page: false,
        latest: Latest::None,
        last_run: None,
        exit_checked: true,
        last_result: None,
        result_checked: true,
        store: snapshot::Store::for_goal(path, options.update_snapshots),
        snapshots: SnapshotCounts::default(),
        violations: Vec::new(),
        violation_lines: Vec::new(),
        acknowledged: Vec::new(),
        leftovers: Vec::new(),
        isolation: None,
        session_line: 0,
        line: 0,
        evidence: Evidence::default(),
        baseline: None,
    };
    let mut outcome = match tokio::time::timeout(timeout, runner.execute(&goal)).await {
        Ok(outcome) => outcome,
        Err(_) => Err(Stop::Failed(runner.failure(
            runner.line,
            format!("The goal did not finish within {} s", timeout.as_secs()),
        ))),
    };
    if let Err(Stop::Failed(failure)) = &mut outcome
        && runner.using_page
    {
        runner.page_evidence(failure).await;
    }
    // A goal that stopped early still has its browsers, and already says why
    // it stopped.
    let _ = runner.browsers.close().await;
    runner.devices.close().await;
    if let Some(session) = runner.session.take() {
        runner.end_session(&session).await;
    }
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

impl Runner<'_> {
    fn failure(&self, line: usize, message: impl Into<String>) -> Box<Failure> {
        let mut failure = Box::new(Failure {
            line,
            section: self.goal.section(line).map(str::to_owned),
            step: self
                .source
                .get(line.wrapping_sub(1))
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
                if let Some(session) = &self.session {
                    failure.output = Some(self.redact(&self.session_tail(session, EVIDENCE_BYTES)));
                    failure.screen = session.screen_text().map(|s| self.shown(&s));
                }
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

    fn remaining(&self) -> Duration {
        self.deadline.saturating_duration_since(Instant::now())
    }

    async fn execute(&mut self, goal: &Goal) -> Result<(), Stop> {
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
        self.using_page = false;
        self.settle_exit()?;
        self.settle_result()?;
        // Pages and apps close before the program, which may be the server
        // they use.
        self.devices.close().await;
        if let Err(message) = self.browsers.close().await {
            return Err(self
                .failure(self.line, format!("The browser did not close: {message}"))
                .into());
        }
        if let Some(session) = self.session.take() {
            self.end_session(&session).await;
        }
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

    /// Fails when the last MCP exchange went unchecked and failed.
    fn settle_result(&mut self) -> Step0 {
        if self.result_checked {
            return Ok(());
        }
        self.result_checked = true;
        if let Some((line, result)) = &self.last_result
            && result["ok"] != true
        {
            let message = format!(
                "{} failed ({}): {}; add `result error {}` after it if that is expected",
                result["method"].as_str().unwrap_or("The request"),
                result["errorClass"].as_str().unwrap_or("unknown"),
                result["error"]["message"].as_str().unwrap_or_default(),
                result["errorClass"].as_str().unwrap_or("CLASS"),
            );
            let mut failure = self.failure(*line, message);
            failure.output =
                Some(self.shown(&serde_json::to_string_pretty(result).unwrap_or_default()));
            return Err(failure);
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

    fn collect_session(&mut self, session: &Session) {
        // A running program's findings count too: `violation` steps saved
        // from a session that was still running must match on replay.
        self.collect(self.session_line, &session.live_violations());
        let exit = session.shared.lock().exit.clone();
        if let Some(exit) = exit {
            self.collect(self.session_line, &exit.violations);
            self.leftovers.extend(exit.leftovers);
        }
    }

    /// Closes a session and keeps its violations, output and recording.
    async fn end_session(&mut self, session: &Session) {
        session.close(false).await;
        self.collect_session(session);
        let tail = self.session_tail(session, TRANSCRIPT_BYTES);
        let cast = session.shared.lock().transcript.cast();
        self.keep_transcript(&format!("--- {}\n{tail}\n", session.id));
        if let Some(cast) = cast {
            self.evidence.casts.push(cast);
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

    /// Appends redacted program output to the transcript evidence.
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

    fn session(&self, line: usize) -> Result<Arc<Session>, Box<Failure>> {
        self.session.clone().ok_or_else(|| {
            self.failure(
                line,
                "This step needs a `terminal` or `mcp` program; start one first, or use `expect` to check a page",
            )
        })
    }

    async fn act(&mut self, line: usize, action: Value) -> Result<Value, Box<Failure>> {
        let session = self.session(line)?;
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
        self.using_page = match &step.kind {
            StepKind::Page(_) => true,
            StepKind::Click(_) | StepKind::Press(_) | StepKind::Close => {
                self.browsers.on_page() || self.devices.on_device()
            }
            _ => false,
        };
        match &step.kind {
            StepKind::Page(step) => self.page_step(line, step).await?,
            StepKind::Click(element) if self.using_page => self.click_on(line, element).await?,
            StepKind::Press(keys) if self.using_page => self.press_on(line, keys).await?,
            StepKind::Close if self.using_page => self.close_page(line).await?,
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
                        let session = self.session(line)?;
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
                let text = self.stream_text(line, stream)?.unwrap_or_default();
                let at = |text: &str| checks::json_at(text, pointer);
                let value = at(&text).map_err(|message| self.failure(line, message))?;
                // Like text checks, either the real value or its placeholder
                // passes.
                if value != *expected && at(&self.redact(&text)).as_ref() != Ok(expected) {
                    let value = at(&self.shown(&text)).unwrap_or(value);
                    return Err(self
                        .failure(
                            line,
                            format!("Expected {expected} at `{pointer}`, got {value}"),
                        )
                        .into());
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
                self.act(line, json!({"action":"type","text":text})).await?;
            }
            StepKind::Paste(text) => {
                self.act(line, json!({"action":"paste","text":text}))
                    .await?;
            }
            StepKind::Press(keys) => {
                self.act(line, json!({"action":"press","keys":keys}))
                    .await?;
            }
            StepKind::Resize { cols, rows } => {
                self.act(line, json!({"action":"resize","cols":cols,"rows":rows}))
                    .await?;
            }
            StepKind::Signal(signal) => {
                self.act(line, json!({"action":"signal","signal":signal}))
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
                self.act(line, json!({"action":"click","text":text,"nth":nth}))
                    .await?;
            }
            StepKind::Close => {
                let session = self.session(line)?;
                self.end_session(&session).await;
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
                self.result_checked = true;
                let Some((_, result)) = &self.last_result else {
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
                    return Err(self.failure(line, message).into());
                }
            }
            StepKind::Answer { action, content } => {
                let mut answer = json!({"action":"mcp_answer","decision":action});
                if !content.is_null() {
                    answer["content"] = content.clone();
                }
                self.act(line, answer).await?;
            }
        }
        Ok(())
    }

    /// Violations of the live session, which settle only when it ends.
    fn gather_live_violations(&mut self) {
        if let Some(session) = self.session.clone() {
            self.collect_session(&session);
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
        let context = self.context().clone();
        let (prepared, _) = context
            .prepare(Kind::Command, argv.clone())
            .await
            .map_err(|error| self.failure(line, setup_message(&error)))?;
        self.isolation
            .get_or_insert_with(|| json!(prepared.applied));
        let removed = crate::isolation::environment::removed_names(&prepared.env);
        self.note_program(
            line,
            Kind::Command,
            &argv,
            &prepared.describe_env(),
            &removed,
        );
        let outcome = command::run_once(prepared, stdin, self.remaining())
            .await
            .map_err(|error| self.failure(line, error.message))?;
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
        self.settle_result()?;
        if let Some(previous) = self.session.take() {
            self.end_session(&previous).await;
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
        self.session = Some(session);
        self.session_line = line;
        self.browsers.select_program();
        self.devices.current = None;
        self.latest = Latest::Session;
        Ok(())
    }

    async fn wait(
        &mut self,
        line: usize,
        condition: &WaitCondition,
        within: Option<Duration>,
    ) -> Step0 {
        let session = self.session(line)?;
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
            .wait(&wait, timeout, None)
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

    async fn exchange(&mut self, line: usize, action: Value, snapshot: Option<&str>) -> Step0 {
        self.settle_result()?;
        let result = self.act(line, action).await?;
        let ok = result["ok"] == true;
        self.last_result = Some((line, result.clone()));
        self.result_checked = false;
        if let Some(name) = snapshot {
            if !ok {
                return self.settle_result();
            }
            let text = serde_json::to_string_pretty(&result["result"]).unwrap_or_default();
            self.snapshot(line, name, &text)?;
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
                .session(line)?
                .screen_text()
                .ok_or_else(|| self.failure(line, "`screen` needs a terminal program"))?,
            (Stream::Result, _) => {
                let (_, result) = self
                    .last_result
                    .as_ref()
                    .ok_or_else(|| self.failure(line, "`result` needs an MCP call before it"))?;
                let value = if result["ok"] == true {
                    &result["result"]
                } else {
                    &result["error"]
                };
                serde_json::to_string_pretty(value).unwrap_or_default()
            }
            (_, Latest::Run) => {
                let (_, outcome) = self.last_run.as_ref().expect("a run is latest");
                output_stream(stream, &outcome.stdout, &outcome.stderr)
            }
            (_, Latest::Session) => {
                let session = self.session(line)?;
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
        let what = match stream {
            Stream::Stdout => "stdout".to_owned(),
            Stream::Stderr => "stderr".to_owned(),
            Stream::Output => "output".to_owned(),
            Stream::Screen => "the screen".to_owned(),
            Stream::Result => "the result".to_owned(),
            Stream::File(path) => format!("file {path}"),
        };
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
            let mut failure = self.failure(line, message);
            // A diff splits lines, so secrets are masked before it is made.
            failure.diff = checked.expected.zip(actual).map(|(expected, actual)| {
                snapshot::diff(&self.goal.mask.apply(&expected), &self.shown(&actual.raw))
            });
            return Err(failure);
        }
        Ok(())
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
