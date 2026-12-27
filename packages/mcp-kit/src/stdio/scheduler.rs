//! Lane queues, worker threads, deadlines, cancellation, confirmation waits
//! and disconnection for one driver: a stdio connection or the HTTP server.
//!
//! The dispatcher thread owns all scheduling state. Workers only run
//! requests and send back an encoded reply or a confirmation step.

use super::observation::{FrameKind, ObservationKind, Settlement, Span, Stage, Trace};
use super::{
    Admission, BudgetStart, Confirm, Context, DeadlineMessages, Elicit, ElicitResume,
    ElicitationPolicy, Handler, Options, Outcome, Outgoing, PROGRESS_BUFFER, Progress, Request,
    Resume, ServeError, Wakeup,
};
use crate::{
    control::Control,
    json::{self, EncodeError},
    rpc::{self, RpcError},
    session::{Decision, Session},
};
use serde_json::Value;
use std::{
    collections::{HashMap, HashSet, VecDeque},
    panic::{self, AssertUnwindSafe},
    sync::{
        Arc,
        mpsc::{self, Receiver, Sender, SyncSender},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

#[cfg(test)]
mod tests;

/// What a queued or running request is, independent of its work.
#[derive(Clone)]
struct Meta {
    binding: super::execution::Binding,
    apps: bool,
    trace: Trace,
    reply_kind: ReplyKind,
    result_schema: Option<crate::ResultSchema>,
    rich_rounds: u8,
    request_context: Option<Arc<crate::RequestContext>>,
    grant: Option<Arc<crate::http::Grant>>,
    id: Option<Value>,
    lane: usize,
    key: Option<String>,
    /// Active budget left at the last suspension, including queue time.
    timeout: Option<Duration>,
    /// The handler's wording for this request's deadline errors.
    deadline: Arc<DeadlineMessages>,
    read_only: bool,
    progress_token: Option<Value>,
    /// The driver asks the user before this tool call's handler runs.
    asks: bool,
}

impl Meta {
    fn queued_expiry(&self) -> &str {
        self.deadline
            .queued
            .as_deref()
            .unwrap_or("Request deadline exceeded before dispatch")
    }

    fn running_expiry(&self) -> &str {
        self.deadline
            .running
            .as_deref()
            .unwrap_or("Request deadline exceeded")
    }
}

enum Work {
    Call(Request),
    Resume(Resume, Decision),
    ElicitResume(ElicitResume, crate::elicitation::Answer),
    /// A legacy tool call the user answered; it runs only when accepted.
    Approved(crate::ToolCall, Decision),
}

struct Job {
    queued: Span,
    meta: Meta,
    work: Work,
    control: Arc<Control>,
    /// A continuation already owns its key from the step that asked to confirm.
    holds_key: bool,
}

#[derive(Clone)]
enum ReplyKind {
    Ordinary,
    Prompt,
    Completion,
    /// A handler read of a dynamic skill's `SKILL.md`, checked against its entry.
    SkillDocument(Arc<crate::SkillCatalog>, String),
    /// A handler listing inside a dynamic skill namespace.
    SkillDirectory(Arc<crate::SkillCatalog>, String),
}

impl ReplyKind {
    fn of(request: &Request, session: &Session) -> Self {
        match request {
            Request::Prompt(_) => Self::Prompt,
            Request::Completion(_) => Self::Completion,
            Request::Method { method, params } => {
                let uri = params["uri"].as_str().unwrap_or_default();
                match session.skills() {
                    Some(skills) if method == "resources/directory/read" => {
                        Self::SkillDirectory(Arc::clone(skills), uri.to_owned())
                    }
                    Some(skills) if method == "resources/read" && skills.dynamic_document(uri) => {
                        Self::SkillDocument(Arc::clone(skills), uri.to_owned())
                    }
                    _ => Self::Ordinary,
                }
            }
            _ => Self::Ordinary,
        }
    }
}

struct Assignment {
    binding: super::execution::Binding,
    context: Context,
    trace: Trace,
    reply_kind: ReplyKind,
    sequence: u64,
    work: Work,
    /// Modern approvals, for a tool call the driver asks about.
    gate: Option<Arc<crate::approval::Approvals>>,
}

enum Finish {
    Elicit(Elicit),
    Bytes(Vec<u8>),
    Interim(Vec<u8>, super::PendingInput),
    Reply(Value),
    Confirm(Confirm),
    Done,
}

struct Running {
    execution: Span,
    meta: Meta,
    worker: usize,
    control: Arc<Control>,
    /// The reply was settled by a deadline or cancellation; discard the outcome.
    answered: bool,
    grace: Option<Instant>,
}

struct Waiting {
    interaction: Span,
    meta: Meta,
    resume: Continuation,
    elicitation: Value,
    holds_key: bool,
    source_closed: Option<Arc<std::sync::atomic::AtomicBool>>,
}

enum Continuation {
    Confirm(Resume),
    Elicit(ElicitResume),
    Approve(crate::ToolCall),
}

impl Continuation {
    fn closed_message(&self) -> &'static str {
        match self {
            Self::Confirm(_) | Self::Approve(_) => "Connection closed before confirmation",
            Self::Elicit(_) => "Connection closed before elicitation",
        }
    }
}

struct LaneState {
    capacity: usize,
    queue: VecDeque<Job>,
    idle: Vec<usize>,
    keys: HashSet<String>,
    running: usize,
    waiting: usize,
}

impl LaneState {
    fn used(&self) -> usize {
        self.queue.len() + self.running + self.waiting
    }

    fn release(&mut self, key: Option<&String>) {
        if let Some(key) = key {
            self.keys.remove(key);
        }
    }

    /// Takes the first queued job whose key is free, in admission order.
    fn next_ready(&mut self) -> Option<Job> {
        let position = self.queue.iter().position(|job| {
            job.holds_key
                || job
                    .meta
                    .key
                    .as_ref()
                    .is_none_or(|key| !self.keys.contains(key))
        })?;
        self.queue.remove(position)
    }
}

struct Worker {
    jobs: Option<SyncSender<Assignment>>,
    thread: Option<JoinHandle<()>>,
}

pub(crate) struct Scheduler {
    execution: super::execution::Execution,
    elicitation_policy: ElicitationPolicy,
    lanes: Vec<LaneState>,
    workers: Vec<Worker>,
    running: HashMap<u64, Running>,
    waiting: Option<Waiting>,
    finished: Receiver<(u64, Finish)>,
    progress: Receiver<(u64, Value)>,
    progress_sender: SyncSender<(u64, Value)>,
    dispatcher: Wakeup,
    sequence: u64,
    timeout: Duration,
    budget_start: BudgetStart,
    release_key_while_waiting: bool,
    disconnect_grace: Duration,
    max_output_bytes: usize,
    disconnected: bool,
    approvals: Arc<crate::approval::Approvals>,
}

/// One submission binds work, protocol identity and diagnostic ownership.
pub(crate) struct Submission {
    pub(crate) trace: Trace,
    pub(crate) id: Option<Value>,
    /// The verified grant of an authorized HTTP request.
    pub(crate) grant: Option<Arc<crate::http::Grant>>,
    pub(crate) request: Request,
    pub(crate) admission: Admission,
    pub(crate) deadline: DeadlineMessages,
    pub(crate) read_only: bool,
    pub(crate) progress_token: Option<Value>,
}

impl Scheduler {
    #[cfg(test)]
    pub(crate) fn start<H: Handler>(
        handler: &Arc<H>,
        options: &Options,
        dispatcher: Wakeup,
    ) -> Result<Self, ServeError> {
        Self::start_inner(handler, options, dispatcher, None)
    }

    pub(crate) fn start_with_catalog<H: Handler>(
        handler: &Arc<H>,
        options: &Options,
        dispatcher: Wakeup,
        catalog: &crate::Catalog,
    ) -> Result<Self, ServeError> {
        Self::start_inner(handler, options, dispatcher, Some(catalog))
    }

    fn start_inner<H: Handler>(
        handler: &Arc<H>,
        options: &Options,
        dispatcher: Wakeup,
        catalog: Option<&crate::Catalog>,
    ) -> Result<Self, ServeError> {
        let (finished_sender, finished) = mpsc::channel();
        let (progress_sender, progress) = mpsc::sync_channel(PROGRESS_BUFFER);
        let mut scheduler = Self {
            execution: super::execution::Execution::new(options, catalog, &dispatcher)?,
            elicitation_policy: options.elicitation.clone(),
            lanes: Vec::new(),
            workers: Vec::new(),
            running: HashMap::new(),
            waiting: None,
            finished,
            progress,
            progress_sender,
            dispatcher,
            sequence: 0,
            timeout: options.timeout,
            budget_start: options.budget_start,
            release_key_while_waiting: options.release_key_while_waiting,
            disconnect_grace: options.disconnect_grace,
            max_output_bytes: options.max_output_bytes,
            disconnected: false,
            approvals: Arc::default(),
        };
        for lane in &options.lanes {
            let mut idle = Vec::new();
            for _ in 0..lane.workers {
                let (jobs, incoming) = mpsc::sync_channel::<Assignment>(1);
                let handler = Arc::clone(handler);
                let finished = finished_sender.clone();
                let dispatcher = scheduler.dispatcher.clone();
                let limit = options.max_output_bytes;
                let thread = thread::Builder::new()
                    .name(format!("mcp-{}", lane.name))
                    .spawn(move || work(&*handler, &incoming, &finished, &dispatcher, limit))
                    .map_err(ServeError::Spawn)?;
                idle.push(scheduler.workers.len());
                scheduler.workers.push(Worker {
                    jobs: Some(jobs),
                    thread: Some(thread),
                });
            }
            scheduler.lanes.push(LaneState {
                capacity: lane.capacity,
                queue: VecDeque::new(),
                idle,
                keys: HashSet::new(),
                running: 0,
                waiting: 0,
            });
        }
        Ok(scheduler)
    }

    /// Queues a request, or refuses it when its lane is missing or full.
    pub(crate) fn admit(&mut self, session: &mut Session, submission: Submission) -> Vec<Outgoing> {
        let Submission {
            mut trace,
            id,
            grant,
            request,
            admission,
            deadline,
            read_only,
            progress_token,
        } = submission;
        let mut out = Vec::new();
        trace.lane(admission.lane);
        let Some(lane) = self.lanes.get_mut(admission.lane) else {
            refuse(
                session,
                id.as_ref(),
                rpc::INTERNAL_ERROR,
                "Request lane is not configured",
                &mut out,
                &trace,
            );
            return out;
        };
        if lane.used() >= lane.capacity {
            refuse(
                session,
                id.as_ref(),
                rpc::SERVER_ERROR,
                "Server request capacity reached",
                &mut out,
                &trace,
            );
            return out;
        }
        let timeout = match self.budget_start {
            BudgetStart::Never => None,
            BudgetStart::Explicit => admission.timeout,
            BudgetStart::Admission | BudgetStart::Dispatch => {
                Some(admission.timeout.unwrap_or(self.timeout))
            }
        };
        let request_context = id.as_ref().and_then(|id| session.request_context(id));
        let binding = match self.execution.reserve(&request, request_context.as_deref()) {
            Ok(binding) => binding,
            Err(message) => {
                refuse(
                    session,
                    id.as_ref(),
                    rpc::SERVER_ERROR,
                    message,
                    &mut out,
                    &trace,
                );
                return out;
            }
        };
        let asks =
            matches!(&request, Request::Tool(call) if session.catalog().driver_asks(&call.name));
        let meta = Meta {
            binding,
            apps: session.supports_apps(id.as_ref()),
            trace,
            reply_kind: ReplyKind::of(&request, session),
            result_schema: match &request {
                Request::Tool(call) => session.catalog().result_schema(&call.name),
                _ => None,
            },
            rich_rounds: 0,
            request_context,
            grant,
            id,
            lane: admission.lane,
            key: admission.key,
            timeout,
            deadline: Arc::new(deadline),
            read_only,
            progress_token,
            asks,
        };
        match request {
            // Modern calls ask on their worker, with an input-required reply.
            Request::Tool(call) if asks && meta.request_context.is_none() => {
                self.begin_approval(session, meta, call, &mut out);
            }
            request => self.lanes[admission.lane].queue.push_back(Job {
                queued: meta.trace.span(Stage::Queue),
                meta,
                work: Work::Call(request),
                control: request_control(timeout),
                holds_key: false,
            }),
        }
        out
    }

    /// Collects finished work and progress, expires deadlines and dispatches queued work.
    pub(crate) fn settle(&mut self, session: &mut Session) -> Vec<Outgoing> {
        let mut out = Vec::new();
        // Progress first, but cap the batch even if workers refill the channel.
        // Otherwise both the dispatcher turn and its outgoing Vec can grow
        // without bound before input, cancellation or deadlines are handled.
        // Progress left behind needs no extra wake-up. The channel holds at most
        // one drain's worth, so any item left after a full drain was enqueued
        // during it; Context::progress wakes the dispatcher after every enqueue,
        // which makes its next wait return immediately.
        for _ in 0..PROGRESS_BUFFER {
            let Ok((sequence, notification)) = self.progress.try_recv() else {
                break;
            };
            if let Some(running) = self.running.get(&sequence)
                && !running.answered
                && running.control.check().is_ok()
            {
                let frame = Outgoing::Value(notification)
                    .observed(&running.meta.trace, FrameKind::Progress);
                out.push(match &running.meta.id {
                    Some(id) => Outgoing::Routed(id.clone(), Box::new(frame)),
                    None => frame,
                });
            }
        }
        while let Ok((sequence, finish)) = self.finished.try_recv() {
            self.complete(session, sequence, finish, &mut out);
        }
        self.withdraw_closed_source(session, &mut out);
        self.expire(session, &mut out, Instant::now());
        self.pump(session, &mut out);
        out
    }

    fn withdraw_closed_source(&mut self, session: &mut Session, out: &mut Vec<Outgoing>) {
        if self
            .waiting
            .as_ref()
            .and_then(|waiting| waiting.source_closed.as_ref())
            .is_some_and(|closed| closed.load(std::sync::atomic::Ordering::Acquire))
            && let Some(waiting) = self.take_waiting()
            && let Continuation::Elicit(resume) = waiting.resume
        {
            if let Some(notice) = session.cancel_confirmation(&waiting.elicitation) {
                out.push(
                    Outgoing::Value(notice).observed(&waiting.meta.trace, FrameKind::Cancellation),
                );
            }
            self.queue_resume(
                waiting.meta,
                Work::ElicitResume(resume, crate::elicitation::Answer::Unavailable),
                false,
            );
        }
    }

    /// Stops a request the client cancelled. The session has already released its ID.
    pub(crate) fn cancel(
        &mut self,
        session: &mut Session,
        id: &Value,
        source: &Trace,
    ) -> Vec<Outgoing> {
        let mut out = Vec::new();
        for lane in &mut self.lanes {
            if let Some(position) = lane
                .queue
                .iter()
                .position(|job| job.meta.id.as_ref() == Some(id))
                && let Some(job) = lane.queue.remove(position)
            {
                source.relate(&job.meta.trace);
                job.meta.trace.settle(Settlement::Cancelled);
                if job.holds_key {
                    lane.release(job.meta.key.as_ref());
                }
            }
        }
        for running in self.running.values_mut() {
            if running.meta.id.as_ref() == Some(id) && !running.answered {
                source.relate(&running.meta.trace);
                running.meta.trace.settle(Settlement::Cancelled);
                running.answered = true;
                running.control.cancel();
            }
        }
        if self
            .waiting
            .as_ref()
            .is_some_and(|waiting| waiting.meta.id.as_ref() == Some(id))
            && let Some(waiting) = self.take_waiting()
        {
            source.relate(&waiting.meta.trace);
            waiting.meta.trace.settle(Settlement::Cancelled);
            if let Some(notice) = session.cancel_confirmation(&waiting.elicitation) {
                out.push(
                    Outgoing::Value(notice).observed(&waiting.meta.trace, FrameKind::Cancellation),
                );
            }
        }
        out
    }

    /// Continues the request whose confirmation `elicitation` was answered.
    pub(crate) fn confirmed(&mut self, elicitation: &Value, decision: Decision, source: &Trace) {
        match self.answered(elicitation, source) {
            Some((meta, Continuation::Confirm(resume), holds_key)) => {
                self.queue_resume(meta, Work::Resume(resume, decision), holds_key);
            }
            // The approved call takes its key like a new call.
            Some((meta, Continuation::Approve(call), _)) => {
                self.queue_resume(meta, Work::Approved(call, decision), false);
            }
            _ => {}
        }
    }

    pub(crate) fn elicited(
        &mut self,
        elicitation: &Value,
        answer: crate::elicitation::Answer,
        source: &Trace,
    ) {
        if let Some((meta, Continuation::Elicit(resume), holds_key)) =
            self.answered(elicitation, source)
        {
            self.queue_resume(meta, Work::ElicitResume(resume, answer), holds_key);
        }
    }

    fn answered(
        &mut self,
        elicitation: &Value,
        source: &Trace,
    ) -> Option<(Meta, Continuation, bool)> {
        if &self.waiting.as_ref()?.elicitation != elicitation {
            return None;
        }
        let wait = self.waiting.take()?;
        source.relate(&wait.meta.trace);
        drop(wait.interaction);
        self.lanes[wait.meta.lane].waiting -= 1;
        Some((wait.meta, wait.resume, wait.holds_key))
    }

    /// Applies the end-of-input rules.
    pub(crate) fn disconnect(&mut self, session: &mut Session) -> Vec<Outgoing> {
        self.execution.close();
        self.approvals.disconnect();
        let mut out = Vec::new();
        self.disconnected = true;
        if let Some(notice) = session.close() {
            let trace = self
                .waiting
                .as_ref()
                .map_or_default(|wait| wait.meta.trace.clone());
            out.push(Outgoing::Value(notice).observed(&trace, FrameKind::Cancellation));
        }
        if let Some(waiting) = self.take_waiting() {
            refuse(
                session,
                waiting.meta.id.as_ref(),
                rpc::REQUEST_CANCELLED,
                waiting.resume.closed_message(),
                &mut out,
                &waiting.meta.trace,
            );
        }
        for lane in &mut self.lanes {
            let mut kept = VecDeque::new();
            for job in lane.queue.drain(..) {
                if job.meta.read_only && matches!(job.work, Work::Call(_)) {
                    kept.push_back(job);
                    continue;
                }
                if job.holds_key
                    && let Some(key) = &job.meta.key
                {
                    lane.keys.remove(key);
                }
                refuse(
                    session,
                    job.meta.id.as_ref(),
                    rpc::REQUEST_CANCELLED,
                    "Connection closed before dispatch",
                    &mut out,
                    &job.meta.trace,
                );
            }
            lane.queue = kept;
        }
        let grace = Instant::now() + self.disconnect_grace;
        for running in self.running.values_mut() {
            if (!running.meta.read_only || running.control.deadline().is_none())
                && !running.answered
            {
                running.grace = Some(grace);
            }
        }
        out
    }

    /// Whether no request is queued, running or awaiting confirmation.
    pub(crate) fn idle(&self) -> bool {
        self.running.is_empty()
            && self.waiting.is_none()
            && self.lanes.iter().all(|lane| lane.queue.is_empty())
    }

    /// How long the dispatcher may sleep before a deadline needs attention.
    pub(crate) fn next_wake(&self) -> Option<Duration> {
        let queue_counts = matches!(
            self.budget_start,
            BudgetStart::Admission | BudgetStart::Explicit
        );
        let queued = self
            .lanes
            .iter()
            .filter(|_| queue_counts)
            .flat_map(|lane| lane.queue.iter().filter_map(|job| job.control.deadline()));
        let running = self.running.values().flat_map(|running| {
            running
                .control
                .deadline()
                .filter(|_| !running.answered)
                .into_iter()
                .chain(running.grace)
        });
        queued
            .chain(running)
            .min()
            .map(|deadline| deadline.saturating_duration_since(Instant::now()))
            .into_iter()
            .chain(
                self.waiting
                    .as_ref()
                    .and_then(|wait| wait.source_closed.as_ref())
                    .map(|_| Duration::from_millis(100)),
            )
            .min()
    }

    /// Cancels all work and joins the workers.
    pub(crate) fn shutdown(&mut self) {
        self.execution.close();
        for running in self.running.values() {
            running.control.cancel();
        }
        for lane in &mut self.lanes {
            lane.queue.clear();
        }
        self.waiting = None;
        for worker in &mut self.workers {
            worker.jobs = None;
        }
        for worker in &mut self.workers {
            if let Some(thread) = worker.thread.take() {
                let _ = thread.join();
            }
        }
        while let Ok((sequence, _)) = self.finished.try_recv() {
            if let Some(running) = self.running.get(&sequence) {
                running
                    .meta
                    .trace
                    .event(ObservationKind::End(Stage::OutputQueue));
                running.meta.trace.event(ObservationKind::Discarded);
            }
        }
        self.running.clear();
    }

    pub(crate) fn finish_process(&self) -> Result<(), ServeError> {
        self.execution.finish()
    }

    pub(crate) fn publish_next(
        &self,
        receiver: &super::ChangeReceiver,
        session: &mut Session,
    ) -> Option<Result<Vec<Value>, crate::ConfigurationError>> {
        self.execution.publish_next(receiver, session)
    }

    fn complete(
        &mut self,
        session: &mut Session,
        sequence: u64,
        finish: Finish,
        out: &mut Vec<Outgoing>,
    ) {
        let Some(mut running) = self.running.remove(&sequence) else {
            return;
        };
        // This handler run is over; a retained ProgressReporter now reports false
        // instead of filling the shared progress buffer. A resumed run gets its own control.
        running.control.cancel();
        drop(running.execution);
        running
            .meta
            .trace
            .event(ObservationKind::End(Stage::OutputQueue));
        // Work that returns after its deadline, even before the next deadline
        // sweep, is answered with the deadline error; its outcome is discarded.
        let expired = !running.answered && running.control.expired();
        let confirming = matches!(finish, Finish::Confirm(_) | Finish::Elicit(_))
            && !running.answered
            && !expired;
        let lane = &mut self.lanes[running.meta.lane];
        lane.running -= 1;
        lane.idle.push(running.worker);
        if !confirming {
            lane.release(running.meta.key.as_ref());
        }
        if running.answered {
            running.meta.trace.event(ObservationKind::Discarded);
            return;
        }
        if expired {
            running.meta.trace.event(ObservationKind::Discarded);
            refuse(
                session,
                running.meta.id.as_ref(),
                rpc::DEADLINE_EXCEEDED,
                running.meta.running_expiry(),
                out,
                &running.meta.trace,
            );
            return;
        }
        // Store the remainder before parking. Human time never creates a deadline
        // or replenishes the execution budget when the answer arrives.
        running.meta.timeout = running.meta.timeout.map(|_| running.control.remaining());
        let deliver = |session: &mut Session| {
            running
                .meta
                .id
                .as_ref()
                .is_some_and(|id| session.finish(id))
        };
        match finish {
            Finish::Interim(bytes, interim) => {
                if !self.disconnected && deliver(session) {
                    running.meta.trace.settle(Settlement::Reply);
                    out.push(
                        Outgoing::Interim(bytes, interim)
                            .observed(&running.meta.trace, FrameKind::Reply),
                    );
                } else {
                    refuse(
                        session,
                        running.meta.id.as_ref(),
                        rpc::REQUEST_CANCELLED,
                        "Connection closed before input could be requested",
                        out,
                        &running.meta.trace,
                    );
                }
            }
            Finish::Bytes(bytes) => {
                running.meta.trace.settle(Settlement::Reply);
                if deliver(session) {
                    out.push(
                        Outgoing::Bytes(bytes).observed(&running.meta.trace, FrameKind::Reply),
                    );
                }
            }
            Finish::Reply(reply) => {
                running.meta.trace.settle(Settlement::Reply);
                if deliver(session) {
                    out.push(
                        Outgoing::Value(reply).observed(&running.meta.trace, FrameKind::Reply),
                    );
                }
            }
            Finish::Done => {
                running.meta.trace.settle(Settlement::NoReply);
                deliver(session);
            }
            Finish::Confirm(confirm) => {
                self.begin_confirmation(session, running.meta, confirm, out);
            }
            Finish::Elicit(elicit) => self.begin_elicitation(session, running.meta, elicit, out),
        }
    }

    fn begin_confirmation(
        &mut self,
        session: &mut Session,
        meta: Meta,
        confirm: Confirm,
        out: &mut Vec<Outgoing>,
    ) {
        // After the input ends no one can answer, and the continuation never runs.
        if self.disconnected {
            self.lanes[meta.lane].release(meta.key.as_ref());
            refuse(
                session,
                meta.id.as_ref(),
                rpc::REQUEST_CANCELLED,
                "Connection closed before confirmation",
                out,
                &meta.trace,
            );
            return;
        }
        if self.refuse_busy(session, &meta, out) {
            return;
        }
        match session.request_confirmation(&confirm.message) {
            Ok((elicitation, request)) => {
                let encoded = {
                    let _encode = meta.trace.span(Stage::Encode);
                    json::encode(&request, self.max_output_bytes)
                };
                let Ok(bytes) = encoded else {
                    meta.trace.event(ObservationKind::EncodeFailed);
                    // The host never saw this form, so withdraw it locally only.
                    session.cancel_confirmation(&elicitation);
                    self.queue_resume(
                        meta,
                        Work::Resume(confirm.resume, Decision::Unavailable),
                        true,
                    );
                    return;
                };
                let interaction = meta.trace.span(Stage::Interaction);
                out.push(Outgoing::Bytes(bytes).observed(&meta.trace, FrameKind::Interaction));
                let holds_key = self.park(&meta);
                self.waiting = Some(Waiting {
                    interaction,
                    meta,
                    resume: Continuation::Confirm(confirm.resume),
                    elicitation,
                    holds_key,
                    source_closed: None,
                });
            }
            Err(decision) => self.queue_resume(meta, Work::Resume(confirm.resume, decision), true),
        }
    }

    /// Asks a legacy client to approve a tool call before it is queued. The
    /// call holds no key while the user decides.
    fn begin_approval(
        &mut self,
        session: &mut Session,
        meta: Meta,
        call: crate::ToolCall,
        out: &mut Vec<Outgoing>,
    ) {
        if self.disconnected {
            refuse(
                session,
                meta.id.as_ref(),
                rpc::REQUEST_CANCELLED,
                "Connection closed before confirmation",
                out,
                &meta.trace,
            );
            return;
        }
        if self.waiting.is_some() {
            self.queue_resume(meta, Work::Approved(call, Decision::Unavailable), false);
            return;
        }
        match session.request_confirmation(&crate::approval::message(&call)) {
            Ok((elicitation, request)) => {
                let encoded = {
                    let _encode = meta.trace.span(Stage::Encode);
                    json::encode(&request, self.max_output_bytes)
                };
                let Ok(bytes) = encoded else {
                    meta.trace.event(ObservationKind::EncodeFailed);
                    session.cancel_confirmation(&elicitation);
                    self.queue_resume(meta, Work::Approved(call, Decision::Unavailable), false);
                    return;
                };
                let interaction = meta.trace.span(Stage::Interaction);
                out.push(Outgoing::Bytes(bytes).observed(&meta.trace, FrameKind::Interaction));
                self.lanes[meta.lane].waiting += 1;
                self.waiting = Some(Waiting {
                    interaction,
                    meta,
                    resume: Continuation::Approve(call),
                    elicitation,
                    holds_key: false,
                    source_closed: None,
                });
            }
            Err(decision) => self.queue_resume(meta, Work::Approved(call, decision), false),
        }
    }

    fn park(&mut self, meta: &Meta) -> bool {
        let lane = &mut self.lanes[meta.lane];
        lane.waiting += 1;
        if self.release_key_while_waiting {
            lane.release(meta.key.as_ref());
            false
        } else {
            meta.key.is_some()
        }
    }

    fn queue_resume(&mut self, meta: Meta, work: Work, holds_key: bool) {
        let control = request_control(meta.timeout);
        let holds_key = holds_key && meta.key.is_some();
        self.lanes[meta.lane].queue.push_front(Job {
            queued: meta.trace.span(Stage::Queue),
            meta,
            work,
            control,
            holds_key,
        });
    }

    fn begin_elicitation(
        &mut self,
        session: &mut Session,
        mut meta: Meta,
        step: Elicit,
        out: &mut Vec<Outgoing>,
    ) {
        let exhausted = self
            .elicitation_policy
            .max_rounds
            .is_some_and(|rounds| meta.rich_rounds >= rounds);
        if self.disconnected || exhausted {
            self.lanes[meta.lane].release(meta.key.as_ref());
            let (code, message) = if self.disconnected {
                (
                    rpc::REQUEST_CANCELLED,
                    "Connection closed before elicitation",
                )
            } else {
                (rpc::INTERNAL_ERROR, "Elicitation round limit exceeded")
            };
            refuse(session, meta.id.as_ref(), code, message, out, &meta.trace);
            return;
        }
        if self.refuse_busy(session, &meta, out) {
            return;
        }
        meta.rich_rounds = meta.rich_rounds.saturating_add(1);
        match session.request_elicitation(step.question) {
            Ok((elicitation, request)) => {
                let encoded = {
                    let _encode = meta.trace.span(Stage::Encode);
                    json::encode(&request, self.max_output_bytes)
                };
                let Ok(bytes) = encoded else {
                    meta.trace.event(ObservationKind::EncodeFailed);
                    session.cancel_confirmation(&elicitation);
                    self.queue_resume(
                        meta,
                        Work::ElicitResume(step.resume, crate::elicitation::Answer::Unavailable),
                        true,
                    );
                    return;
                };
                let interaction = meta.trace.span(Stage::Interaction);
                out.push(Outgoing::Bytes(bytes).observed(&meta.trace, FrameKind::Interaction));
                let holds_key = self.park(&meta);
                self.waiting = Some(Waiting {
                    interaction,
                    meta,
                    resume: Continuation::Elicit(step.resume),
                    elicitation,
                    holds_key,
                    source_closed: step.source_closed,
                });
            }
            Err(answer) => self.queue_resume(meta, Work::ElicitResume(step.resume, answer), true),
        }
    }

    fn refuse_busy(&mut self, session: &mut Session, meta: &Meta, out: &mut Vec<Outgoing>) -> bool {
        let Some(waiting) = &self.waiting else {
            return false;
        };
        let error = RpcError::new(
            -32000,
            "Human input is already pending; answer or cancel the pending request, then retry",
        )
        .with_data(serde_json::json!({
            "code": "human_input_busy",
            "requestId": waiting.meta.id,
        }));
        self.lanes[meta.lane].release(meta.key.as_ref());
        refuse_error(session, meta.id.as_ref(), &error, out, &meta.trace);
        true
    }

    fn take_waiting(&mut self) -> Option<Waiting> {
        let waiting = self.waiting.take()?;
        let lane = &mut self.lanes[waiting.meta.lane];
        lane.waiting -= 1;
        if waiting.holds_key {
            lane.release(waiting.meta.key.as_ref());
        }
        Some(waiting)
    }

    fn expire(&mut self, session: &mut Session, out: &mut Vec<Outgoing>, now: Instant) {
        // A dispatch-started budget has not begun while its request waits.
        let queue_counts = matches!(
            self.budget_start,
            BudgetStart::Admission | BudgetStart::Explicit
        );
        for lane in self.lanes.iter_mut().filter(|_| queue_counts) {
            let mut kept = VecDeque::new();
            for job in lane.queue.drain(..) {
                if job.control.deadline().is_none_or(|deadline| now < deadline) {
                    kept.push_back(job);
                    continue;
                }
                if job.holds_key
                    && let Some(key) = &job.meta.key
                {
                    lane.keys.remove(key);
                }
                refuse(
                    session,
                    job.meta.id.as_ref(),
                    rpc::DEADLINE_EXCEEDED,
                    job.meta.queued_expiry(),
                    out,
                    &job.meta.trace,
                );
            }
            lane.queue = kept;
        }
        for running in self.running.values_mut() {
            if !running.answered
                && running
                    .control
                    .deadline()
                    .is_some_and(|deadline| now >= deadline)
            {
                running.answered = true;
                running.control.cancel();
                refuse(
                    session,
                    running.meta.id.as_ref(),
                    rpc::DEADLINE_EXCEEDED,
                    running.meta.running_expiry(),
                    out,
                    &running.meta.trace,
                );
            }
            if running.grace.is_some_and(|grace| now >= grace) {
                running.grace = None;
                running.control.cancel();
            }
        }
    }

    fn pump(&mut self, session: &mut Session, out: &mut Vec<Outgoing>) {
        let now = Instant::now();
        let from_dispatch = self.budget_start == BudgetStart::Dispatch;
        for lane in &mut self.lanes {
            while let Some(&worker) = lane.idle.last() {
                let Some(mut job) = lane.next_ready() else {
                    break;
                };
                drop(job.queued);
                if from_dispatch {
                    // The remaining budget starts now, after the queue wait.
                    job.control = request_control(job.meta.timeout);
                }
                let Some(sequence) = self.sequence.checked_add(1) else {
                    if job.holds_key {
                        lane.release(job.meta.key.as_ref());
                    }
                    refuse(
                        session,
                        job.meta.id.as_ref(),
                        rpc::INTERNAL_ERROR,
                        "Request assignment limit reached",
                        out,
                        &job.meta.trace,
                    );
                    continue;
                };
                self.sequence = sequence;
                job.meta.trace = job.meta.trace.assigned(sequence, worker);
                let execution = job.meta.trace.span(Stage::Worker);
                let progress = job
                    .meta
                    .progress_token
                    .clone()
                    .map(|token| Progress::Local {
                        token,
                        sequence,
                        sender: self.progress_sender.clone(),
                        dispatcher: self.dispatcher.clone(),
                    });
                let assignment = Assignment {
                    binding: job.meta.binding.clone(),
                    context: Context {
                        #[cfg(all(feature = "worker-process", any(unix, windows)))]
                        execution: job.meta.binding.clone(),
                        apps: job.meta.apps,
                        result_schema: job.meta.result_schema.clone(),
                        protocol: job.meta.request_context.clone(),
                        grant: job.meta.grant.clone(),
                        id: job.meta.id.clone(),
                        observation_ids: job.meta.trace.ids(),
                        control: Arc::clone(&job.control),
                        progress,
                    },
                    trace: job.meta.trace.clone(),
                    reply_kind: job.meta.reply_kind.clone(),
                    sequence,
                    gate: (job.meta.asks && matches!(job.work, Work::Call(_)))
                        .then(|| Arc::clone(&self.approvals)),
                    work: job.work,
                };
                lane.idle.pop();
                let sent = self.workers[worker]
                    .jobs
                    .as_ref()
                    .is_some_and(|jobs| jobs.send(assignment).is_ok());
                if !sent {
                    // A stopped worker leaves the idle list for good.
                    if job.holds_key {
                        lane.release(job.meta.key.as_ref());
                    }
                    refuse(
                        session,
                        job.meta.id.as_ref(),
                        rpc::INTERNAL_ERROR,
                        "Request worker is unavailable",
                        out,
                        &job.meta.trace,
                    );
                    continue;
                }
                lane.running += 1;
                if let Some(key) = &job.meta.key {
                    lane.keys.insert(key.clone());
                }
                let grace = (self.disconnected
                    && (!job.meta.read_only || job.control.deadline().is_none()))
                .then(|| now + self.disconnect_grace);
                self.running.insert(
                    sequence,
                    Running {
                        execution,
                        meta: job.meta,
                        worker,
                        control: job.control,
                        answered: false,
                        grace,
                    },
                );
            }
        }
    }
}

fn request_control(timeout: Option<Duration>) -> Arc<Control> {
    Arc::new(timeout.map_or_else(Control::without_deadline, Control::new))
}

impl Drop for Scheduler {
    fn drop(&mut self) {
        self.shutdown();
        let _ = self.finish_process();
    }
}

/// Sends an error reply for `id` if the session still expects one.
fn refuse(
    session: &mut Session,
    id: Option<&Value>,
    code: i32,
    message: &str,
    out: &mut Vec<Outgoing>,
    trace: &Trace,
) {
    refuse_error(session, id, &RpcError::new(code, message), out, trace);
}

fn refuse_error(
    session: &mut Session,
    id: Option<&Value>,
    error: &RpcError,
    out: &mut Vec<Outgoing>,
    trace: &Trace,
) {
    trace.settle(match error.code {
        rpc::DEADLINE_EXCEEDED => Settlement::Deadline,
        rpc::REQUEST_CANCELLED => Settlement::Disconnected,
        _ => Settlement::Refused,
    });
    if let Some(id) = id
        && session.finish(id)
    {
        out.push(
            Outgoing::Value(rpc::failure(id.clone(), error)).observed(trace, FrameKind::Reply),
        );
    }
}

fn work<H: Handler>(
    handler: &H,
    incoming: &Receiver<Assignment>,
    finished: &Sender<(u64, Finish)>,
    dispatcher: &Wakeup,
    limit: usize,
) {
    while let Ok(assignment) = incoming.recv() {
        let context = assignment.context;
        let rich_resumed = matches!(assignment.work, Work::ElicitResume(..));
        let resumed = rich_resumed || matches!(assignment.work, Work::Resume(..));
        let outcome = panic::catch_unwind(AssertUnwindSafe(|| {
            let outcome = {
                let _handler = (!matches!(&assignment.work, Work::Call(Request::Resource(_))))
                    .then(|| {
                        assignment
                            .trace
                            .span_with_parent(Stage::Handler, Stage::Worker)
                    });
                run(
                    handler,
                    &assignment.binding,
                    assignment.work,
                    assignment.gate.as_deref(),
                    &context,
                )
            };
            let outcome = assignment.binding.retain(outcome);
            let outcome = checked_outcome(&assignment.reply_kind, outcome);
            let outcome = match outcome {
                Outcome::Confirm(confirm) if context.protocol.is_some() => {
                    let _handler = assignment
                        .trace
                        .span_with_parent(Stage::Handler, Stage::Worker);
                    (confirm.resume)(Decision::Unavailable, &context)
                }
                outcome => outcome,
            };
            let _validation = assignment
                .trace
                .span_with_parent(Stage::Validation, Stage::Worker);
            let outcome = checked_skill_reply(
                &assignment.reply_kind,
                checked_outcome(&assignment.reply_kind, outcome),
            );
            match (&context.result_schema, outcome) {
                (Some(schema), Outcome::Tool(result)) if context.protocol.is_none() => match schema
                    .validate_checked(&result, false, &|| context.check())
                {
                    Ok(()) => Outcome::Tool(result),
                    Err(error) if error.kind == crate::schema::ArgumentErrorKind::Interrupted => {
                        Outcome::Done
                    }
                    Err(error) => Outcome::Method(Err(RpcError::new(
                        rpc::INTERNAL_ERROR,
                        if error.kind == crate::schema::ArgumentErrorKind::Limit {
                            "Tool result exceeds schema validation limits"
                        } else {
                            "Tool result does not match its output schema"
                        },
                    ))),
                },
                (
                    Some(_),
                    Outcome::Method(Ok(_))
                    | Outcome::Resource(_)
                    | Outcome::ResourceWithCache(..)
                    | Outcome::Prompt(_)
                    | Outcome::Completion(_)
                    | Outcome::Directory(_)
                    | Outcome::Bundled(_),
                ) => Outcome::Method(Err(RpcError::new(
                    rpc::INTERNAL_ERROR,
                    "Tool call requires a typed tool result",
                ))),
                (_, outcome) => outcome,
            }
        }));
        if outcome.is_err() {
            assignment.trace.event(ObservationKind::Panicked);
        }
        let encoding = assignment
            .trace
            .span_with_parent(Stage::Encode, Stage::Worker);
        let finish = settle(
            context.id.as_ref(),
            outcome,
            resumed || context.protocol.is_some(),
            limit,
            context.protocol.as_deref(),
            rich_resumed,
            &assignment.trace,
        );
        drop(encoding);
        assignment
            .trace
            .event(ObservationKind::Start(Stage::OutputQueue));
        if finished.send((assignment.sequence, finish)).is_err() {
            return;
        }
        dispatcher.wake();
    }
}

/// Runs one assignment's work on its handler.
fn run<H: Handler>(
    handler: &H,
    binding: &super::execution::Binding,
    work: Work,
    gate: Option<&crate::approval::Approvals>,
    context: &Context,
) -> Outcome {
    match (work, gate) {
        (Work::Call(Request::Resource(read)), _) => Outcome::Bundled(read),
        (Work::Call(Request::Tool(call)), Some(gate)) => {
            gated_call(gate, handler, binding, &call, context)
        }
        (Work::Call(request), _) => binding.call(handler, request, context),
        (Work::Approved(call, Decision::Accepted), _) => {
            binding.call(handler, Request::Tool(call), context)
        }
        (Work::Approved(call, decision), _) => {
            Outcome::Tool(crate::approval::refused(&call.name, decision))
        }
        (Work::Resume(resume, decision), _) => resume(decision, context),
        (Work::ElicitResume(resume, answer), _) => resume(answer, context),
    }
}

/// Runs a modern tool call the user must approve, or replies with the question.
fn gated_call<H: Handler>(
    gate: &crate::approval::Approvals,
    handler: &H,
    binding: &super::execution::Binding,
    call: &crate::ToolCall,
    context: &Context,
) -> Outcome {
    let Some(protocol) = context.protocol.as_deref() else {
        return Outcome::Tool(crate::approval::refused(&call.name, Decision::Unavailable));
    };
    if let Some(reply) = Option::<Outcome>::from(gate.check(protocol, call)) {
        return reply;
    }
    let outcome = binding.call(handler, Request::Tool(call.clone()), context);
    let interim = match &outcome {
        Outcome::PendingInput(pending) => pending.result(),
        Outcome::InputRequired(interim) => interim,
        _ => return outcome,
    };
    if !gate.keep_continuation(protocol, call, interim) {
        return Outcome::Method(Err(RpcError::new(
            rpc::INTERNAL_ERROR,
            "Cannot retain approved retry state. Check the tool's effects before calling it again.",
        )));
    }
    outcome
}

fn checked_outcome(kind: &ReplyKind, outcome: Outcome) -> Outcome {
    let valid = matches!(
        (kind, &outcome),
        (_, Outcome::Method(Err(_)) | Outcome::Task(Err(_)))
            | (
                ReplyKind::Prompt,
                Outcome::Prompt(_)
                    | Outcome::Confirm(_)
                    | Outcome::Elicit(_)
                    | Outcome::InputRequired(_)
                    | Outcome::PendingInput(_),
            )
            | (ReplyKind::Completion, Outcome::Completion(_))
            | (
                ReplyKind::SkillDocument(..),
                Outcome::Resource(_)
                    | Outcome::ResourceWithCache(..)
                    | Outcome::ResourceNotFound(_)
                    | Outcome::Confirm(_)
                    | Outcome::Elicit(_)
                    | Outcome::InputRequired(_)
                    | Outcome::PendingInput(_),
            )
            | (
                ReplyKind::SkillDirectory(..),
                Outcome::Directory(_) | Outcome::ResourceNotFound(_),
            )
    ) || matches!(kind, ReplyKind::Ordinary)
        && !matches!(outcome, Outcome::Directory(_));
    if valid {
        return outcome;
    }
    Outcome::Method(Err(RpcError::new(
        rpc::INTERNAL_ERROR,
        match kind {
            ReplyKind::Completion => "Completion requires a typed complete result",
            ReplyKind::Prompt => "Prompt retrieval requires a typed prompt result",
            ReplyKind::SkillDocument(..) => "Dynamic SKILL.md requires a typed resource result",
            ReplyKind::SkillDirectory(..) => "Directory reads require a typed directory result",
            ReplyKind::Ordinary => "Directory results answer only directory reads",
        },
    )))
}

/// Refuses dynamic skill replies a host would reject: a `SKILL.md` whose
/// frontmatter differs from its entry, or a malformed directory listing.
/// Input steps pass; the reply that ends the request is checked.
fn checked_skill_reply(kind: &ReplyKind, outcome: Outcome) -> Outcome {
    let checked = match (kind, &outcome) {
        (
            ReplyKind::SkillDocument(skills, uri),
            Outcome::Resource(result) | Outcome::ResourceWithCache(result, _),
        ) => skills.check_read(uri, result),
        (ReplyKind::SkillDirectory(skills, uri), Outcome::Directory(result)) => {
            skills.check_directory(uri, result)
        }
        _ => Ok(()),
    };
    match checked {
        Ok(()) => outcome,
        Err(error) => Outcome::Method(Err(RpcError::new(
            rpc::INTERNAL_ERROR,
            match error {
                crate::SkillError::Reply(reason) => reason,
                _ => "Invalid dynamic skill reply",
            },
        ))),
    }
}

fn settle(
    id: Option<&Value>,
    outcome: thread::Result<Outcome>,
    resumed: bool,
    limit: usize,
    context: Option<&crate::RequestContext>,
    rich_resumed: bool,
    trace: &Trace,
) -> Finish {
    // A notification's outcome, including a confirmation step, has no reply.
    let Some(id) = id else {
        return Finish::Done;
    };
    let internal = |message: &str| {
        Finish::Reply(rpc::failure(
            id.clone(),
            &RpcError::new(rpc::INTERNAL_ERROR, message),
        ))
    };
    match outcome {
        Err(_) => internal("Request failed"),
        Ok(Outcome::Task(Ok(result))) => match context {
            Some(context) => match context.validate_task_result(&result).and_then(|()| {
                context
                    .encode_task_payload(id, &result, limit, &|| Ok(()))
                    .map_err(|_| {
                        trace.event(ObservationKind::EncodeFailed);
                        RpcError::new(
                            rpc::INTERNAL_ERROR,
                            "Cannot encode task response within its output limit",
                        )
                    })
            }) {
                Ok(bytes) => Finish::Bytes(bytes),
                Err(error) => Finish::Reply(rpc::failure(id.clone(), &error)),
            },
            None => internal("Tasks require modern protocol metadata"),
        },
        Ok(Outcome::Tool(result)) => encoded(id, &result, limit, context, trace),
        Ok(Outcome::Completion(result)) => encoded(id, &result, limit, context, trace),
        Ok(Outcome::Prompt(result)) => match context {
            Some(context) => encoded(id, &result, limit, Some(context), trace),
            None => {
                if let Ok(bytes) = result.encode_legacy(id, limit, &|| Ok(())) {
                    Finish::Bytes(bytes)
                } else {
                    trace.event(ObservationKind::EncodeFailed);
                    internal("Cannot encode prompt result for legacy request")
                }
            }
        },
        Ok(Outcome::Resource(result)) => encoded(id, &result, limit, context, trace),
        Ok(Outcome::Bundled(read)) => encoded(id, read.result(), limit, context, trace),
        Ok(Outcome::Directory(result)) => encoded(id, &result, limit, context, trace),
        Ok(Outcome::ResourceWithCache(result, policy)) => {
            encoded_with_cache(id, &result, limit, context, Some(policy), trace)
        }
        Ok(Outcome::ResourceNotFound(uri)) => {
            let code = if context.is_some() {
                rpc::INVALID_PARAMS
            } else {
                rpc::RESOURCE_NOT_FOUND
            };
            Finish::Reply(rpc::failure(
                id.clone(),
                &RpcError::new(code, "Resource not found")
                    .with_data(serde_json::json!({"uri":uri})),
            ))
        }
        Ok(Outcome::InputRequired(result)) => encoded_interim(id, &result, limit, context, trace),
        Ok(Outcome::PendingInput(input)) => {
            match encoded_interim(id, input.result(), limit, context, trace) {
                Finish::Bytes(bytes) => Finish::Interim(bytes, input),
                finish => finish,
            }
        }
        Ok(Outcome::Method(Ok(value))) => {
            if context.is_some()
                && ["resultType", "ttlMs", "cacheScope"]
                    .iter()
                    .any(|key| value.get(*key).is_some())
            {
                return internal("Method result overrides protocol-owned fields");
            }
            encoded(id, &value, limit, context, trace)
        }
        Ok(Outcome::Task(Err(error)) | Outcome::Method(Err(error))) => match context {
            Some(context) => {
                if let Ok(bytes) = context.encode_error(id, &error, limit, &|| Ok(())) {
                    Finish::Bytes(bytes)
                } else {
                    trace.event(ObservationKind::EncodeFailed);
                    internal("Cannot encode error response within its output limit")
                }
            }
            None => Finish::Reply(rpc::failure(id.clone(), &error)),
        },
        Ok(Outcome::Done) => internal("Request produced no reply"),
        Ok(Outcome::Elicit(_)) if context.is_some() || (resumed && !rich_resumed) => internal(
            "Use typed interim input for modern calls; confirmation cannot resume into rich input",
        ),
        Ok(Outcome::Elicit(step)) => Finish::Elicit(step),
        Ok(Outcome::Confirm(_)) if rich_resumed => {
            internal("Rich elicitation cannot resume into legacy confirmation")
        }
        Ok(Outcome::Confirm(_)) if resumed => internal("Request asked for confirmation twice"),
        Ok(Outcome::Confirm(confirm)) => Finish::Confirm(confirm),
    }
}

fn encoded_interim(
    id: &Value,
    result: &crate::InputRequiredResult,
    limit: usize,
    context: Option<&crate::RequestContext>,
    trace: &Trace,
) -> Finish {
    let result = context
        .ok_or_else(|| {
            RpcError::new(
                rpc::INTERNAL_ERROR,
                "Input-required results require modern protocol metadata",
            )
        })
        .and_then(|context| context.interim(result));
    match result {
        Ok(value) => encoded(id, &value, limit, None, trace),
        Err(error) => Finish::Reply(rpc::failure(id.clone(), &error)),
    }
}

fn encoded(
    id: &Value,
    result: &(impl crate::modern::CompletePayload + ?Sized),
    limit: usize,
    context: Option<&crate::RequestContext>,
    trace: &Trace,
) -> Finish {
    encoded_with_cache(id, result, limit, context, None, trace)
}

fn encoded_with_cache(
    id: &Value,
    result: &(impl crate::modern::CompletePayload + ?Sized),
    limit: usize,
    context: Option<&crate::RequestContext>,
    cache: Option<crate::CachePolicy>,
    trace: &Trace,
) -> Finish {
    let encoded = context.map_or_else(
        || rpc::encode_success(id, result, limit, &|| Ok(())),
        |context| context.encode_with_cache(id, result, cache, limit, &|| Ok(())),
    );
    if encoded.is_err() {
        trace.event(ObservationKind::EncodeFailed);
    }
    match encoded {
        Err(EncodeError::ValidationLimit) => Finish::Reply(rpc::failure(
            id.clone(),
            &RpcError::new(
                rpc::INTERNAL_ERROR,
                "Tool result exceeds schema validation limits",
            ),
        )),
        Ok(bytes) => Finish::Bytes(bytes),
        Err(EncodeError::TooLarge { .. } | EncodeError::Interrupted) => {
            Finish::Reply(rpc::failure(
                id.clone(),
                &RpcError::new(rpc::INTERNAL_ERROR, "Response exceeds output limit"),
            ))
        }
        Err(EncodeError::Invalid) => Finish::Reply(rpc::failure(
            id.clone(),
            &RpcError::new(rpc::INTERNAL_ERROR, "Cannot encode response"),
        )),
    }
}
