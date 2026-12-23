//! Foreground agent Tasks. A background owner drives the native protocol
//! independently of MCP calls. Only the starting connection can send input.

mod ordinary;
mod store;

use super::{envelopes, input, tasks};
use crate::{
    features::{
        agents::relay::{Resume, Run, Stop, StopCheck},
        reporting::{Agent, Evidence, Measurement, Outcome as TraceOutcome},
        tracing::{Capture, Launch, Tags},
    },
    interface::{cli::Cli, hash},
    workspaces::{
        self, Error,
        client::agent_terminal::{Start, relay_feed::Feed},
    },
};
use canonic_mcp_kit::{
    RequestContext, RpcError,
    stdio::{Context, Outcome},
    task::{State, TaskRequest, TaskResult},
};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, VecDeque},
    path::{Path, PathBuf},
    sync::{
        Arc, Condvar, Mutex, OnceLock, PoisonError,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::Duration,
};

const POLL: Duration = Duration::from_millis(50);

pub(super) fn owns(request: &TaskRequest) -> bool {
    store::id(request.id().as_str())
}

#[derive(Default)]
pub(super) struct Runs {
    pending: input::Store<ordinary::Pending>,
    owner: OnceLock<String>,
    unbound_project: OnceLock<PathBuf>,
    disconnected: AtomicBool,
    jobs: Mutex<BTreeMap<String, Arc<Signals>>>,
    retired: Condvar,
    resumes: Mutex<VecDeque<(String, Resume)>>,
    /// Wakes the connection's agent report observer for each new turn.
    observer: OnceLock<super::resources::Waker>,
}

#[derive(Default)]
struct Signals {
    /// The project state and workspace of the turn.
    target: (PathBuf, String),
    /// The turn's milestones, once its agent is launched.
    feed: OnceLock<Arc<Feed>>,
    changed: AtomicBool,
    cancelled: AtomicBool,
    interrupted: AtomicBool,
    watches: Mutex<Vec<(String, std::sync::Weak<AtomicBool>)>>,
}

impl Signals {
    fn withdraw(&self, questions: Option<&canonic_mcp_kit::elicitation::Requests>) {
        let live = questions.map(canonic_mcp_kit::elicitation::Requests::as_value);
        self.watches
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .retain(|(key, weak)| {
                let Some(flag) = weak.upgrade() else {
                    return false;
                };
                if live.as_ref().is_none_or(|live| live.get(key).is_none()) {
                    flag.store(true, Ordering::Release);
                    return false;
                }
                true
            });
    }
}

impl Runs {
    pub(super) fn observe(&self, waker: super::resources::Waker) {
        let _ = self.observer.set(waker);
    }

    /// The project state and workspace of each live turn this connection
    /// started, for notification.
    pub(super) fn workspaces(&self) -> Vec<(PathBuf, String)> {
        self.jobs
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .values()
            .map(|signals| signals.target.clone())
            .collect()
    }

    pub(super) fn disconnect(&self) {
        self.pending.disconnect();
        self.disconnected.store(true, Ordering::Release);
        self.resumes
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clear();
        let jobs = self.jobs.lock().unwrap_or_else(PoisonError::into_inner);
        drop(
            self.retired
                .wait_timeout_while(jobs, Duration::from_secs(1), |jobs| !jobs.is_empty()),
        );
    }

    pub(super) fn call(
        self: &Arc<Self>,
        base: &Cli,
        root: PathBuf,
        arguments: &Value,
        context: &Context,
    ) -> Outcome {
        let Some(protocol) = context
            .request_context()
            .filter(|protocol| protocol.require_tasks().is_ok())
        else {
            return self.ordinary(base, root, arguments, context);
        };
        if protocol.request_state.is_some() || protocol.input_responses.is_some() {
            return Outcome::Method(Err(RpcError::new(
                -32602,
                "Agent Tasks accept decisions through tasks/update",
            )));
        }
        match RunInput::new(root, arguments) {
            Ok(input) => Outcome::Task(self.admit(
                base,
                input,
                arguments,
                client_fingerprint(protocol),
                Some(protocol.capabilities.clone()),
            )),
            Err(error) => Outcome::Tool(envelopes::result(envelopes::workspace_error(&error))),
        }
    }

    fn admit(
        self: &Arc<Self>,
        base: &Cli,
        input: RunInput,
        arguments: &Value,
        client: Result<String, RpcError>,
        capabilities: Option<Value>,
    ) -> Result<TaskResult, RpcError> {
        let root = self.project(
            base,
            arguments["project"].as_str().map(|_| input.root.as_path()),
        )?;
        let id = match arguments["request_id"].as_str() {
            Some(id) if workspaces::model::valid_id(id) => id.to_owned(),
            Some(_) => {
                return Err(RpcError::new(
                    -32602,
                    "request_id must be 32 lowercase hexadecimal digits",
                ));
            }
            None => workspaces::model::id().map_err(|_| store::unavailable())?,
        };
        let id = store::task_id(&id);
        if self.owner.get().is_none() {
            let _ = self
                .owner
                .set(workspaces::model::id().map_err(|_| store::unavailable())?);
        }
        let owner = self.owner.get().expect("connection owner initialized");
        let fingerprint = hash::digest(
            &serde_json::to_vec(&(&input.root, &input.workspace, arguments))
                .map_err(|_| store::unavailable())?,
        );
        // Wait for the ledger first: holding `jobs` meanwhile would delay
        // every other call, cancellation and disconnect on this connection.
        let writer = store::lock(&root)?;
        let mut jobs = self.jobs.lock().unwrap_or_else(PoisonError::into_inner);
        let (snapshot, lease) = store::reserve(writer, &root, &id, owner, &client?, fingerprint)?;
        if let Some(lease) = lease {
            let signals = Arc::new(Signals {
                target: (input.root.clone(), input.workspace.clone()),
                ..Signals::default()
            });
            jobs.insert(id.clone(), Arc::clone(&signals));
            if let Some(observer) = self.observer.get() {
                observer.wake();
            }
            let job = store::Job {
                root,
                id: id.clone(),
                _lease: lease,
            };
            let runs = Arc::clone(self);
            if thread::Builder::new()
                .name("hub-agent-task".into())
                .spawn(move || {
                    let outcome = runs.run(&job, &signals, input, capabilities.as_ref());
                    if let Err(error) = store::patiently(|| true, || job.finish(outcome.clone())) {
                        eprintln!("hub: agent Task could not settle: {}", error.message);
                    }
                    signals.withdraw(None);
                    runs.jobs
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .remove(&job.id);
                    runs.retired.notify_all();
                })
                .is_err()
            {
                // The slot was released when the worker closure was dropped. A
                // subsequent read reconciles this reserved record as interrupted.
                jobs.remove(&id);
            }
        }
        Ok(TaskResult::Created(snapshot))
    }

    fn project(&self, base: &Cli, target: Option<&Path>) -> Result<PathBuf, RpcError> {
        if self.unbound_project.get().is_none()
            && let Ok(root) = tasks::root(base)
        {
            return Ok(root);
        }
        if let Some(target) = target {
            let root = workspaces::project::root_of(target)
                .canonicalize()
                .map_err(|_| store::unavailable())?;
            let bound = self.unbound_project.get_or_init(|| root.clone());
            if bound != &root {
                return Err(RpcError::new(
                    -32602,
                    "Connect Hub in the requested project before starting another agent Task",
                ));
            }
        }
        self.unbound_project.get().cloned().ok_or_else(|| {
            RpcError::new(
                -32602,
                "Connect Hub in the agent Task's project to manage it",
            )
        })
    }

    pub(super) fn manage(
        &self,
        base: &Cli,
        request: &TaskRequest,
        protocol: &RequestContext,
    ) -> Result<TaskResult, RpcError> {
        let root = self.project(base, None)?;
        let writer = store::lock(&root)?;
        if matches!(request, TaskRequest::Get { .. }) {
            return store::manage(&writer, &root, request, protocol, None, || {});
        }
        // Keep registration and signalling ordered around the durable update.
        let jobs = self.jobs.lock().unwrap_or_else(PoisonError::into_inner);
        let signals = jobs.get(request.id().as_str());
        let reply = store::manage(
            &writer,
            &root,
            request,
            protocol,
            self.owner.get().map(String::as_str),
            || {
                if let Some(signals) = signals {
                    signals.interrupted.store(true, Ordering::Release);
                }
            },
        )?;
        if let Some(signals) = signals {
            if matches!(request, TaskRequest::Cancel { .. }) {
                signals.cancelled.store(true, Ordering::Release);
            } else {
                signals.changed.store(true, Ordering::Release);
            }
        }
        Ok(reply)
    }

    fn resume(
        &self,
        token: &str,
        root: &Path,
        workspace: &str,
        kind: &str,
        prepare: impl FnOnce() -> workspaces::Result<MeasurementStart>,
    ) -> workspaces::Result<(Resume, MeasurementStart)> {
        let (index, resume) = {
            let mut resumes = self.resumes.lock().unwrap_or_else(PoisonError::into_inner);
            let index = resumes
                .iter()
                .position(|(key, resume)| {
                    key == token
                        && resume.root == root
                        && resume.workspace == workspace
                        && resume.kind == kind
                })
                .ok_or_else(|| Error::new("agent_relay_resume", "The relay continuation is unknown, used or belongs to another connection, workspace or agent kind"))?;
            let (_, resume) = resumes.remove(index).expect("located resume");
            (index, resume)
        };
        match prepare() {
            Ok(prepared) => Ok((resume, prepared)),
            Err(error) => {
                let mut resumes = self.resumes.lock().unwrap_or_else(PoisonError::into_inner);
                if !self.disconnected.load(Ordering::Acquire)
                    && resumes.len() < canonic_mcp_kit::pending::CAPACITY
                {
                    let index = index.min(resumes.len());
                    resumes.insert(index, (token.to_owned(), resume));
                }
                Err(error)
            }
        }
    }

    fn offer_resume(&self, resume: Resume) -> Option<String> {
        let token = input::state("agent-relay-resume:").ok()?;
        let mut resumes = self.resumes.lock().ok()?;
        if self.disconnected.load(Ordering::Acquire) {
            return None;
        }
        if resumes.len() == canonic_mcp_kit::pending::CAPACITY {
            resumes.pop_front();
        }
        resumes.push_back((token.clone(), resume));
        Some(token)
    }

    fn run(
        self: &Arc<Self>,
        job: &store::Job,
        signals: &Arc<Signals>,
        input: RunInput,
        capabilities: Option<&Value>,
    ) -> State {
        let connection = Arc::clone(self);
        let state = Arc::clone(signals);
        let workspace = input.workspace.clone();
        let stop: StopCheck = Arc::new(move || {
            if connection.disconnected.load(Ordering::Acquire) {
                Some(Stop::Interrupted)
            } else if state.interrupted.load(Ordering::Acquire) {
                Some(Stop::Unsaved)
            } else {
                state
                    .cancelled
                    .load(Ordering::Acquire)
                    .then_some(Stop::Cancelled)
            }
        });
        // A caller that supplies a recovery ID can cancel even before it receives
        // the creation reply. Check durable intent before starting native work.
        let requested = store::patiently(|| stop().is_none(), || job.cancel_requested());
        let result = requested.and_then(|cancel| {
            let stopped = stop();
            if cancel || stopped.is_some() {
                if let Err(error) = input.capture_before_launch(stopped.unwrap_or(Stop::Cancelled))
                {
                    eprintln!("hub: stopped relay trace unavailable ({})", error.code);
                }
                return Ok(None);
            }
            self.drive(job, signals, input, capabilities, &stop)
                .map(Some)
        });
        let interrupted = |cause| store::interrupted(cause, Some(&workspace));
        match (result, stop()) {
            (Ok(Some(state)), _) => state,
            (_, Some(Stop::Interrupted)) => interrupted(store::Interruption::Disconnected),
            (_, Some(Stop::Unsaved)) => interrupted(store::Interruption::Unsaved),
            (Ok(None), _) => State::Cancelled,
            (Err(_), _) if signals.cancelled.load(Ordering::Acquire) => State::Cancelled,
            (Err(error), _) => State::Failed(error),
        }
    }

    fn drive(
        &self,
        job: &store::Job,
        signals: &Signals,
        input: RunInput,
        capabilities: Option<&Value>,
        stop: &StopCheck,
    ) -> Result<State, RpcError> {
        let (mut child, notice) = match self.launch(input, stop) {
            Ok(running) => running,
            Err(error) if stop().is_none() => return Ok(failure(&error)),
            Err(_) => return Err(store::unavailable()),
        };
        if let Some(feed) = child.feed() {
            let _ = signals.feed.set(Arc::clone(feed));
        }
        let mut previous = None;
        loop {
            let changed = signals.changed.swap(false, Ordering::AcqRel);
            if let Some(state) = self.advance(&mut child, notice.as_ref(), stop, POLL)? {
                return Ok(state);
            }
            let questions = child.questions();
            signals.withdraw(questions.as_ref());
            if let Some(questions) = &questions
                && let Some(capabilities) = capabilities
                && let Err(error) = questions.require_capabilities(capabilities)
            {
                let error = child.reject_input(&error.message);
                return Ok(failure(&with_notice(error, notice.as_ref())));
            }
            let observation = (child.progress(), questions);
            if changed || previous.as_ref() != Some(&observation) {
                let (progress, questions) = &observation;
                let message = if questions.is_some() {
                    "Agent turn needs input"
                } else {
                    progress
                };
                let answers = match job.publish(questions.as_ref(), message) {
                    Ok(answers) => answers,
                    Err(error) if store::busy(&error) => {
                        signals.changed.store(true, Ordering::Release);
                        previous = Some(observation);
                        continue;
                    }
                    Err(_) => {
                        // The next advance sees this stop and ends the child
                        // with it, unless the turn has already finished.
                        signals.interrupted.store(true, Ordering::Release);
                        continue;
                    }
                };
                for (key, answer) in answers {
                    // Drain withdrawals and completion again after committing
                    // consumption. The native relay ignores a key it has withdrawn.
                    if let Some(state) =
                        self.advance(&mut child, notice.as_ref(), stop, Duration::ZERO)?
                    {
                        return Ok(state);
                    }
                    if let Err(error) = child.settle(&key, &answer) {
                        if stop().is_some() {
                            return Err(store::unavailable());
                        }
                        return Ok(failure(&with_notice(error, notice.as_ref())));
                    }
                }
            }
            previous = Some(observation);
        }
    }

    /// Advances the native turn and returns its settled state, if any.
    fn advance(
        &self,
        child: &mut Run,
        notice: Option<&ReportNotice>,
        stop: &StopCheck,
        wait: Duration,
    ) -> Result<Option<State>, RpcError> {
        match child.advance(wait) {
            Ok(Some(mut result)) => {
                if let Some(token) = child
                    .resumable()
                    .and_then(|resume| self.offer_resume(resume))
                {
                    result["resume"] = Value::String(token);
                }
                if let Some(notice) = notice {
                    result
                        .as_object_mut()
                        .expect("agent result object")
                        .extend(notice.fields());
                }
                Ok(Some(complete(result)))
            }
            Ok(None) => Ok(None),
            Err(_) if stop().is_some() => Err(store::unavailable()),
            Err(error) => Ok(Some(failure(&with_notice(error, notice)))),
        }
    }
}

struct RunInput {
    root: PathBuf,
    workspace: String,
    agent: Agent,
    kind: String,
    prompt: String,
    model: Option<String>,
    resume: Option<String>,
    measure: Option<bool>,
    evidence: Evidence,
    tags: Tags,
}

impl RunInput {
    fn capture_before_launch(&self, stop: Stop) -> workspaces::Result<()> {
        let execution = workspaces::model::id()?;
        if let Some(capture) = Capture::begin(
            &self.root,
            Launch {
                workspace: &self.workspace,
                execution: &execution,
                agent: &self.kind,
                requested_model: self.model.as_deref(),
                tags: self.tags.clone(),
                parent: None,
                relay: true,
                resumed_session: None,
            },
        )? {
            let outcome = match stop {
                Stop::Cancelled => TraceOutcome::Cancelled,
                Stop::Interrupted | Stop::Unsaved => TraceOutcome::Interrupted,
            };
            capture.settle(outcome)?;
        }
        Ok(())
    }

    fn new(root: PathBuf, arguments: &Value) -> workspaces::Result<Self> {
        let prompt = arguments["prompt"].as_str().expect("validated prompt");
        if prompt.trim().is_empty() || prompt.len() > 128 * 1024 {
            return Err(Error::new(
                "invalid_arguments",
                "The relay prompt must contain text and hold at most 128 KiB",
            ));
        }
        let linked = super::selections::linked_workspace(arguments)?;
        let workspace =
            workspaces::select_id(&root, arguments["workspace"].as_str().or(linked.as_deref()))?;
        let kind = arguments["kind"].as_str().expect("validated kind");
        let adapter = crate::features::agents::adapter(kind)?;
        let agent = adapter.reporting_agent().ok_or_else(|| {
            Error::new(
                "agent_capability",
                "Input relay is not available for this agent kind",
            )
        })?;
        let resume = arguments["resume"].as_str().map(str::to_owned);
        if resume.is_some() && !adapter.supports_relay_resume() {
            return Err(Error::new(
                "agent_relay_resume",
                "Relay follow-up is not supported for this agent kind",
            ));
        }
        Ok(Self {
            root,
            workspace,
            agent,
            kind: kind.to_owned(),
            prompt: prompt.to_owned(),
            model: arguments["model"].as_str().map(str::to_owned),
            resume,
            measure: arguments["measure"].as_bool(),
            evidence: Evidence::from_input(arguments)?,
            tags: crate::features::tracing::tags_from_json(arguments)?,
        })
    }
}

type MeasurementStart = (Option<Measurement>, Option<ReportNotice>);

impl Runs {
    fn launch(
        &self,
        input: RunInput,
        stop: &StopCheck,
    ) -> workspaces::Result<(Run, Option<ReportNotice>)> {
        let RunInput {
            root,
            workspace,
            agent,
            kind,
            prompt,
            model,
            resume,
            measure,
            evidence,
            tags,
        } = input;
        let execution = workspaces::model::id()?;
        let prepare =
            || match Measurement::begin(&root, &workspace, &execution, agent, measure, evidence) {
                Ok(measurement) => Ok((measurement, None)),
                Err(error) if measure.is_none() || error.code == "report_capacity" => {
                    Ok((None, Some(ReportNotice::from_error(error))))
                }
                Err(error) => Err(error),
            };
        let (resume, (measurement, notice)) = if let Some(token) = resume {
            let (resume, prepared) = self.resume(&token, &root, &workspace, &kind, prepare)?;
            (Some(resume), prepared)
        } else {
            (None, prepare()?)
        };
        let start = Start {
            workspace,
            kind,
            model,
            request_id: Some(execution),
            ..Start::default()
        };
        let child = Run::start(&root, &start, prompt, resume, measurement, tags, stop)
            .map_err(|error| with_notice(error, notice.as_ref()))?;
        Ok((child, notice))
    }
}

struct ReportNotice {
    status: &'static str,
    code: String,
    id: Option<String>,
}

impl ReportNotice {
    fn from_error(error: Error) -> Self {
        let status = if error.code == "report_capacity" {
            "incomplete"
        } else {
            "unavailable"
        };
        Self {
            status,
            code: error.code,
            id: error
                .context
                .get("report_id")
                .and_then(Value::as_str)
                .filter(|id| workspaces::model::valid_id(id))
                .map(str::to_owned),
        }
    }

    fn fields(&self) -> impl Iterator<Item = (String, Value)> {
        [
            ("report_status", Some(Value::from(self.status))),
            ("report_error", Some(Value::from(self.code.clone()))),
            ("report_id", self.id.clone().map(Value::from)),
        ]
        .into_iter()
        .filter_map(|(key, value)| value.map(|value| (key.into(), value)))
    }
}

fn with_notice(mut error: Error, notice: Option<&ReportNotice>) -> Error {
    if let Some(notice) = notice {
        error.context.extend(notice.fields());
    }
    error
}

fn failure(error: &Error) -> State {
    State::Completed(envelopes::result(envelopes::workspace_error(error)))
}

fn complete(mut result: Value) -> State {
    let payload = envelopes::result(envelopes::success(2, result.clone()));
    if serde_json::to_vec(&payload).is_ok_and(|bytes| bytes.len() <= store::RESULT_BYTES) {
        return State::Completed(payload);
    }
    let text = result["text"].as_str().unwrap_or_default();
    result["text"] = json!(&text[..text.floor_char_boundary(text.len().min(4096))]);
    result["text_truncated"] = json!(true);
    State::Completed(envelopes::result(envelopes::success(2, result)))
}

fn client_fingerprint(protocol: &RequestContext) -> Result<String, RpcError> {
    serde_json::to_vec(&protocol.client_info)
        .map(|bytes| hash::digest(&bytes))
        .map_err(|_| store::unavailable())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn agent_task_result_keeps_outcome_and_resume_when_text_exceeds_budget() {
        let state = complete(json!({"text":"\n\"".repeat(32_000),"outcome":"completed",
            "execution":"execution", "workspace_id":"workspace", "resume":"token", "report_id":"report"}));
        let State::Completed(payload) = state else {
            panic!("completed result")
        };
        assert!(serde_json::to_vec(&payload).unwrap().len() <= store::RESULT_BYTES);
        let result = &payload.structured_content.unwrap()["data"];
        assert_eq!(result["text_truncated"], true);
        assert_eq!(result["text"].as_str().unwrap().len(), 4096);
        assert_eq!(result["outcome"], "completed");
        assert_eq!(result["report_id"], "report");
        assert_eq!(result["resume"], "token");
    }
}
