//! Live agent terminals and local operator attachment.

pub(crate) mod detached;
mod permission_observation;
pub(crate) mod wait;

use super::{
    AgentTerminal, Error, RawMode, Result, admit_shell, check_terminal_cancellation, focus, model,
    owned, relay, window,
};
use crate::{
    execution::{
        coordination::application_exit_observed,
        graph::Execution,
        process::terminal::{DATA, RESIZE, read_frame, resize, write_frame},
    },
    features::agents::{
        AgentAdapter, TerminalBusy, TerminalScreen,
        api::{TERMINAL_PAGE_LIMITS, TERMINAL_PAGE_MIN},
        codex,
        milestones::{Event, Journal, Screen, ScreenWatch, Source, TaskWatch},
        permission_mode::Selection,
        terminal_turn_observable,
    },
    workspaces::{manager, project, storage},
};
use canonic_mcp_kit::page::{self, Position, Scope};
use nix::{
    errno::Errno,
    poll::{PollFd, PollFlags, PollTimeout, poll},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, VecDeque},
    io::{self, IsTerminal},
    net::Shutdown,
    os::fd::AsFd,
    os::unix::{
        fs::PermissionsExt,
        net::{UnixListener, UnixStream},
    },
    path::{Path, PathBuf},
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    thread,
    time::{Duration, Instant},
};

const RETAINED_BYTES: usize = 64 * 1024;
const CLOSED_SESSION_SWEEP_THRESHOLD: usize = 16;
const WRITE_TIMEOUT: Duration = Duration::from_millis(500);
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(2);
const ATTACHED: u8 = 16;
const ATTACH: u8 = 17;
pub(super) const RESUME_CAPTURE: u8 = 18;
const REPLAY: u8 = 19;
/// A follower's request for the terminal's state and milestones, answered
/// with one JSON frame.
const OBSERVE: u8 = 20;
/// The first CLI attachment can consume output even if startup already exited.
const ATTACH_STARTED: u8 = 21;
/// How long a closed terminal's owner still answers followers, so the last
/// milestones reach them.
const CLOSED_GRACE: Duration = Duration::from_secs(5);
const DETACH_KEY: u8 = 0x1d; // Ctrl+]
/// Output this recent means the screen may still be changing.
const QUIET: Duration = Duration::from_secs(1);
/// Maximum queued Codex OSC 7501 transitions kept between `track` ticks.
const CODEX_PENDING_MAX: usize = 64;
const NOT_OBSERVABLE: &str = "not_observable";
/// The largest message written into a terminal, as one pasted turn.
const MESSAGE_BYTES: usize = 32 * 1024;

type SessionKey = (PathBuf, String);
type SessionsById = BTreeMap<SessionKey, Slot>;

#[derive(Default)]
pub(crate) struct Sessions(Mutex<SessionsById>);

#[derive(Serialize, Deserialize)]
pub(crate) struct Start {
    pub workspace: String,
    pub kind: String,
    pub model: Option<String>,
    pub prompt: Option<String>,
    pub request_id: Option<String>,
    pub config: Option<PathBuf>,
    #[serde(
        default,
        skip_serializing_if = "crate::features::tracing::Tags::is_empty"
    )]
    pub tags: crate::features::tracing::Tags,
}

struct Launch<'a> {
    root: &'a Path,
    workspace: &'a str,
    kind: &'a str,
    requested_model: Option<&'a str>,
    tags: &'a crate::features::tracing::Tags,
    config: Option<&'a Path>,
    argv: Vec<String>,
    pending_prompt: Option<&'a str>,
    id: String,
    path: PathBuf,
    digest: String,
}

struct Operator {
    terminal: Arc<Terminal>,
    listener: Listener,
    closed: UnixStream,
    launch_files: Option<tempfile::TempDir>,
}

impl Operator {
    fn serve(self, replay_digest: Option<&str>) {
        serve_operator(
            &self.terminal,
            &self.listener.socket,
            &self.closed,
            replay_digest,
        );
        drop(self.launch_files);
        detached::serve_completed(&self.terminal, &self.listener.socket);
    }
}

impl<'a> Launch<'a> {
    fn new(root: &'a Path, input: &'a Start) -> Result<Self> {
        let invocation = crate::features::agents::capabilities::terminal_invocation(
            &input.kind,
            input.model.as_deref(),
            input.prompt.as_deref(),
        )?;
        let id = input.request_id.clone().map_or_else(model::id, Ok)?;
        let path = socket_path(root, &id)?;
        // Preserve replay identity for launches that selected host behavior.
        let legacy_mode: Option<&str> = None;
        let mut digest = crate::interface::hash::digest(&serde_json::to_vec(&(
            &input.workspace,
            &input.kind,
            &input.config,
            &invocation.argv,
            invocation.pending_prompt,
            legacy_mode,
        ))?);
        if !input.tags.is_empty() {
            digest = crate::interface::hash::digest(&serde_json::to_vec(&(digest, &input.tags))?);
        }
        Ok(Self {
            root,
            workspace: &input.workspace,
            kind: &input.kind,
            requested_model: input.model.as_deref(),
            tags: &input.tags,
            config: input.config.as_deref(),
            argv: invocation.argv,
            pending_prompt: invocation.pending_prompt,
            id,
            path,
            digest,
        })
    }

    /// The start result, with the permission mode the terminal launched with
    /// when that is known.
    fn result(&self, permission_mode: Option<&Selection>) -> Value {
        let mut result = json!({
            "outcome": "terminal_started",
            "kind": self.kind,
            "workspace_id": self.workspace,
            "execution": self.id,
            "attach_command": crate::features::agents::attach_command(self.root, &self.id),
        });
        if let Some(prompt) = self.pending_prompt {
            result["pending_prompt"] = json!(prompt);
        }
        if let Some(mode) = permission_mode {
            mode.extend(&mut result);
        }
        crate::features::tracing::terminal_identity(self.root, &self.id, &mut result);
        result
    }

    /// The start result for a replay of the terminal another process owns,
    /// with the permission mode that owner launched with. An owner from an
    /// earlier Hub doesn't report one.
    fn replayed_result(&self) -> Value {
        let mut result = self.result(None);
        permission_observation::read(&self.path, HANDSHAKE_TIMEOUT, &mut result);
        result
    }

    fn listen(&self) -> Result<Listener> {
        let endpoint = manager::admission::endpoint_root(self.root)?;
        storage::directory(&endpoint.path().join("a"))?;
        Listener::bind(self.path.clone())
    }

    /// The launch setup, with the permission mode Hub selected for the adapter
    /// already among its arguments.
    fn prepare(
        &self,
        state: &model::Registry,
    ) -> Result<(TerminalSetup, Option<Selection>, PathBuf)> {
        use crate::features::agents::{adapter, prepare_publication};
        let registered = state.workspaces.get(self.workspace).ok_or_else(|| {
            Error::new(
                "workspace_missing",
                "the selected workspace is no longer registered",
            )
        })?;
        let checkout = registered.checkout.path.clone();
        if let Some(operation) = state.operations.get(&registered.operation_id) {
            crate::execution::coordination::verify_checkout(registered, operation)?;
        }
        prepare_publication(self.root, registered, self.kind);
        let program = installed_program(&self.argv[0])?;
        let adapter = adapter(self.kind)?;
        let mode = Selection::for_launch(self.kind, &checkout)?;
        let mut setup = adapter.prepare_terminal(self.root, state, registered, program)?;
        if matches!(mode, Some(Selection::Auto(_))) && setup.fallback.is_some() {
            // A user-only session excludes the project hooks just verified.
            let mut error = Error::new(
                "agent_shield_not_ready",
                "Claude cannot load the required Shield hooks without reviewed project settings.",
            );
            error.context.insert(
                "next".into(),
                crate::integrations::agent_config::publication::checkout::setup_action(&checkout),
            );
            return Err(error);
        }
        let mode = setup.fallback.clone().map(Selection::HostDefault).or(mode);
        setup
            .arguments
            .extend(mode.iter().flat_map(Selection::arguments));
        Ok((setup, mode, checkout))
    }

    fn open(&self, cancelled: impl Fn() -> bool + Sync) -> Result<(Session, Operator)> {
        use crate::features::{
            reporting::Outcome,
            tracing::{Capture, Launch},
        };

        let cancelled = Some(&cancelled as &(dyn Fn() -> bool + Sync));
        check_terminal_cancellation(cancelled)?;
        // Reserve the ID before preparing launch configuration.
        let listener = self.listen()?;
        let state = storage::Store::snapshot(self.root)?;
        if state.executions.executions.contains_key(&self.id)
            || state
                .history
                .get(&self.id)
                .is_some_and(|entry| entry.kind == model::HistoryKind::Execution)
        {
            return Err(Error::new(
                "terminal_missing",
                "The previous terminal is unavailable. Use a new request ID to start another.",
            ));
        }
        let parent = crate::workspaces::closure::caller::Caller::current().direct_agent(&state);
        let mut trace = match Capture::begin(
            self.root,
            Launch {
                workspace: self.workspace,
                execution: &self.id,
                agent: self.kind,
                requested_model: self.requested_model,
                tags: self.tags.clone(),
                parent: parent.as_deref(),
                relay: false,
                resumed_session: None,
            },
        ) {
            Ok(trace) => trace,
            Err(error) => {
                eprintln!("hub: agent terminal trace unavailable ({})", error.code);
                None
            }
        };
        let result = self.open_reserved(&state, listener, cancelled, &mut trace);
        if let Err(error) = &result
            && let Some(trace) = trace
        {
            let outcome = if error.code == "request_cancelled" {
                Outcome::Cancelled
            } else {
                Outcome::Failed
            };
            let _ = trace.settle(outcome);
        }
        result
    }

    fn open_reserved(
        &self,
        state: &model::Registry,
        listener: Listener,
        cancelled: Option<&(dyn Fn() -> bool + Sync)>,
        trace: &mut Option<crate::features::tracing::Capture>,
    ) -> Result<(Session, Operator)> {
        let (
            TerminalSetup {
                program,
                arguments,
                codex_hook_review,
                launch_files,
                fallback: _,
            },
            permission_mode,
            checkout,
        ) = self.prepare(state)?;
        // Task changes count from the terminal's start.
        let task =
            load_task(self.root, state, self.workspace).map(|document| TaskWatch::new(&document));
        let mut argv = self.argv.clone();
        argv[0] = program;
        argv.splice(1..1, arguments);
        check_terminal_cancellation(cancelled)?;
        let output_scope =
            crate::features::pagination::scope("agent_terminal_read", &model::id()?)?;
        let (_, stream, owner) = admit_shell(
            self.root,
            self.workspace,
            &argv,
            None,
            None,
            self.config,
            false,
            false,
            None,
            Some(&self.id),
            Some(AgentTerminal {
                kind: self.kind,
                codex_hook_review,
            }),
            cancelled,
        )?;
        check_terminal_cancellation(cancelled)?;
        stream.set_write_timeout(Some(WRITE_TIMEOUT))?;
        let mut journal = Journal::new(model::id()?, &self.id, self.workspace, self.kind);
        if !terminal_turn_observable(self.kind) {
            journal.push(Event::new(
                "agent.unknown",
                Source::Terminal,
                json!({"reason": NOT_OBSERVABLE}),
            ));
        }
        let initial_size = window();
        let terminal = Arc::new(Terminal {
            state: Mutex::new(State {
                journal,
                attached_size: Some(resize(initial_size.rows, initial_size.cols)),
                // Give Codex a bounded startup window to emit its first OSC 7501
                // report without resetting on non-OSC redraws.
                codex_grace_until: (self.kind == "codex").then(|| Instant::now() + QUIET),
                ..State::default()
            }),
            stream,
            output_scope,
            workspace: self.workspace.to_owned(),
            kind: self.kind.to_owned(),
            checkout,
            config: self.config.map(Path::to_path_buf),
            permission_mode,
        });
        let session = Session {
            terminal: Arc::clone(&terminal),
            _owner: owner,
        };
        let output = Arc::clone(&terminal);
        let (wake, closed) = UnixStream::pair()?;
        thread::Builder::new().spawn(move || {
            capture(&output);
            drop(wake);
        })?;
        let tracked = Arc::clone(&terminal);
        let root = self.root.to_path_buf();
        let capture = trace.take();
        thread::Builder::new().spawn(move || {
            track(&root, &tracked, task);
            if let Some(capture) = capture {
                settle_trace(&root, capture);
            }
        })?;
        Ok((
            session,
            Operator {
                terminal,
                listener,
                closed,
                launch_files,
            },
        ))
    }
}

/// A foreground agent launched with protocol pipes instead of a terminal UI.
pub(crate) struct ProtocolSession {
    pub(crate) execution: String,
    pub(crate) checkout: PathBuf,
    pub(crate) stream: UnixStream,
    pub(crate) owner: UnixStream,
    /// The permission mode Hub selected for a launch whose adapter supports one.
    pub(crate) permission_mode: Option<Selection>,
    _permission_observation: Option<UnixStream>,
    _launch_files: Option<tempfile::TempDir>,
}

impl ProtocolSession {
    /// Ends the agent of a finished turn as completed. A stop recorded earlier
    /// keeps its own reason. Without a manager that accepts this, closing the
    /// owner channel ends the agent.
    pub(crate) fn complete(&self, root: &Path) {
        let _ = super::request(
            root,
            super::Action::StopExecution {
                execution: self.execution.clone(),
                reason: Some("completed".into()),
            },
            false,
        );
    }

    /// Whether someone stopped this execution or removed its workspace. An agent
    /// told to stop can still report that its turn finished.
    pub(crate) fn stopped(&self, root: &Path) -> bool {
        storage::Store::snapshot(root).is_ok_and(|state| {
            state
                .executions
                .executions
                .get(&self.execution)
                .is_some_and(|execution| {
                    matches!(
                        execution.reason.as_deref(),
                        Some("user_stop" | "interrupt" | "workspace_closing")
                    )
                })
        })
    }

    /// A private pipe can close before the manager commits the guard's failure.
    /// Keep the owner while briefly waiting for this execution's committed outcome.
    pub(crate) fn failure(&self, root: &Path, cancelled: impl Fn() -> bool) -> Option<Error> {
        let started = Instant::now();
        let mut deadline = started + Duration::from_secs(1);
        let mut awaiting_exit_commit = false;
        let mut readable = false;
        while !cancelled() {
            let state = storage::Store::snapshot(root).ok()?;
            let execution = state.executions.executions.get(&self.execution)?;
            if let Some(error) = protocol_failure(&state, execution) {
                return Some(error);
            }
            if execution.phase.terminal()
                || (awaiting_exit_commit && !owned::connected(&self.owner))
            {
                break;
            }
            let now = Instant::now();
            if now >= deadline {
                // Closing stdout and stderr need not end the agent. Give an
                // observed exit the full owner window through a manager pause.
                if awaiting_exit_commit
                    || !owned::connected(&self.owner)
                    || !protocol_application_exited(&state, execution)
                {
                    break;
                }
                awaiting_exit_commit = true;
                deadline = started + owned::OUTCOME_LIMIT;
            }
            owned::wait_for_outcome(
                &self.owner,
                deadline
                    .saturating_duration_since(now)
                    .min(Duration::from_millis(50)),
                &mut readable,
            );
        }
        None
    }
}

pub(super) fn protocol_failure(state: &model::Registry, execution: &Execution) -> Option<Error> {
    let mut error = Error::new("agent_execution_failed", execution.failure.as_ref()?);
    error
        .context
        .insert("execution".into(), json!(execution.id));
    if let Some(reason) = &execution.reason {
        error.context.insert("reason".into(), json!(reason));
    }
    if let Some(code) = execution
        .roots
        .get("command")
        .and_then(|id| state.executions.instances.get(id))
        .and_then(|instance| instance.exit_code)
    {
        error.context.insert("exit_code".into(), json!(code));
    }
    error.context.insert(
        "next".into(),
        json!({
            "tool":"process_list", "arguments":{"workspace":execution.workspace_id}
        }),
    );
    Some(error)
}

fn protocol_application_exited(state: &model::Registry, execution: &Execution) -> bool {
    execution
        .roots
        .get("command")
        .and_then(|id| state.runs.get(id))
        .is_some_and(|run| application_exit_observed(run, "command"))
}

#[cfg(test)]
impl ProtocolSession {
    pub(crate) fn fixture(stream: UnixStream, owner: UnixStream) -> Self {
        Self {
            execution: "fixture-execution".into(),
            checkout: PathBuf::from("/workspace"),
            stream,
            owner,
            permission_mode: None,
            _permission_observation: None,
            _launch_files: None,
        }
    }
}

pub(crate) fn open_protocol(
    root: &Path,
    input: &Start,
    arguments: impl IntoIterator<Item = String>,
    cancelled: &(dyn Fn() -> bool + Sync),
) -> Result<ProtocolSession> {
    let launch = Launch::new(root, input)?;
    let state = storage::Store::snapshot(root)?;
    check_terminal_cancellation(Some(cancelled))?;
    let (setup, permission_mode, checkout) = launch.prepare(&state)?;
    let permission_observation = permission_mode
        .as_ref()
        .map(|mode| permission_observation::serve(launch.listen()?, mode))
        .transpose()?;
    let argv = std::iter::once(setup.program)
        .chain(setup.arguments)
        .chain(arguments)
        .collect::<Vec<_>>();
    let (execution, stream, owner) = admit_shell(
        root,
        launch.workspace,
        &argv,
        None,
        None,
        launch.config,
        true,
        false,
        None,
        Some(&launch.id),
        Some(AgentTerminal {
            kind: launch.kind,
            codex_hook_review: setup.codex_hook_review,
        }),
        Some(cancelled),
    )?;
    Ok(ProtocolSession {
        execution,
        checkout,
        stream,
        owner,
        permission_mode,
        _permission_observation: permission_observation,
        _launch_files: setup.launch_files,
    })
}

pub(crate) struct TerminalSetup {
    pub(crate) program: String,
    pub(crate) arguments: Vec<String>,
    pub(crate) codex_hook_review: bool,
    pub(crate) launch_files: Option<tempfile::TempDir>,
    /// A restricted session must not inherit Shield-backed auto mode.
    pub(crate) fallback: Option<crate::features::agents::permission_mode::Reason>,
}

struct Session {
    terminal: Arc<Terminal>,
    _owner: UnixStream,
}

struct Slot {
    digest: String,
    session: Option<Session>,
}

struct Reservation<'a> {
    sessions: &'a Sessions,
    key: SessionKey,
    published: bool,
}

impl Reservation<'_> {
    fn publish(mut self, session: Session) {
        let mut sessions = self.sessions.sessions();
        sessions
            .get_mut(&self.key)
            .expect("owned reservation")
            .session = Some(session);
        self.published = true;
    }
}

impl Drop for Reservation<'_> {
    fn drop(&mut self) {
        if !self.published {
            self.sessions.sessions().remove(&self.key);
        }
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        let _ = self.terminal.stream.shutdown(Shutdown::Both);
    }
}

struct Terminal {
    state: Mutex<State>,
    stream: UnixStream,
    output_scope: Scope,
    workspace: String,
    kind: String,
    /// Use the launched workspace's configuration, including an explicit selection.
    checkout: PathBuf,
    config: Option<PathBuf>,
    /// The permission mode Hub launched Claude Code with; replays report it.
    permission_mode: Option<Selection>,
}

#[derive(Default)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "independent terminal lifecycle flags, each read on its own"
)]
struct State {
    journal: Journal,
    /// The last milestones after the terminal closed are journaled.
    sealed: bool,
    /// Bytes shown to the user during attachment never enter this buffer.
    output: Vec<u8>,
    start: u64,
    closed: bool,
    operator: Option<Arc<UnixStream>>,
    capture_paused: bool,
    attached_size: Option<[u8; 4]>,
    delivering: bool,
    /// When output, or a delivered message, last reached the terminal.
    changed: Option<Instant>,
    /// The first retained byte written after the last private attachment;
    /// earlier bytes no longer show the current screen.
    observed_from: u64,
    /// Whether the latest observed terminal progress report shows a running
    /// turn; it outlives the retained bytes during a long turn.
    running: bool,
    /// Whether a Claude screen update since the last `track()` poll positively
    /// showed a running turn (`Busy::Working`), so fast spinner ticks never
    /// hide a transition that resolves a pending prompt or marks a turn.
    claude_worked: bool,
    /// Latest Codex OSC 7501 status report; outlives the retained bytes during
    /// a long turn and clears on private attachment or `state=clear`.
    codex_status: Option<codex::terminal::Status>,
    /// Exclude output belonging to a previous turn or a completed prompt.
    codex_frame: u64,
    /// Newly arrived Codex OSC 7501 transitions waiting for `track()` to feed
    /// into `ScreenWatch`, so fast turns and back-to-back prompts within one
    /// chunk or poll interval are never dropped.
    codex_pending: VecDeque<Screen>,
    /// Absolute byte offset after the last Codex OSC 7501 report already
    /// processed, preventing duplicate handling across chunk rescans.
    codex_scanned_to: u64,
    /// Deadline until which a Codex terminal with no OSC 7501 report yet stays
    /// in startup grace (`output_active`) instead of emitting `not_observable`.
    codex_grace_until: Option<Instant>,
}

impl State {
    fn append(&mut self, kind: &str, bytes: &[u8]) {
        self.changed = Some(Instant::now());
        let observed = self.observed_offset();
        let before = self.output.len();
        self.output.extend_from_slice(bytes);
        // Rescan the observed bytes that could start a report split across
        // the chunk boundary.
        if let Some(observer) = crate::features::agents::adapter(kind)
            .ok()
            .and_then(AgentAdapter::terminal_screen)
        {
            let start = before
                .saturating_sub(observer.progress_report_max())
                .max(observed);
            if let Some(running) = observer.progress(&self.output[start..]) {
                self.running = running;
            }
            // Once a poll interval has seen a working frame, later chunks
            // cannot unset it, so skip reparsing the frame on every chunk.
            if !self.claude_worked
                && matches!(
                    observer.input_ready(&self.output[observed..], self.running),
                    Err(TerminalBusy::Working)
                )
            {
                self.claude_worked = true;
            }
        } else if kind == "codex" {
            let start = before
                .saturating_sub(codex::terminal::STATUS_REPORT_MAX)
                .max(observed);
            for (end, report) in codex::terminal::reports(&self.output[start..]) {
                let abs_end = self.start + (start + end) as u64;
                if abs_end <= self.codex_scanned_to {
                    continue;
                }
                let previous = self.codex_scanned_to;
                self.codex_scanned_to = abs_end;
                self.codex_grace_until = None;
                let screen = match report {
                    codex::terminal::Report::Status(status) => {
                        if !matches!(status, codex::terminal::Status::Blocked { .. }) {
                            self.codex_frame = abs_end;
                        } else if matches!(
                            self.codex_status,
                            Some(codex::terminal::Status::Blocked { .. })
                        ) && self.codex_status.as_ref() != Some(&status)
                        {
                            self.codex_frame = previous;
                        }
                        let screen = codex_status_screen(
                            &status,
                            &self.output[self.codex_offset()..start + end],
                        );
                        self.codex_status = Some(status);
                        screen
                    }
                    codex::terminal::Report::Clear => {
                        self.codex_frame = abs_end;
                        self.codex_status = None;
                        Screen::Unknown(NOT_OBSERVABLE)
                    }
                };
                if self.codex_pending.len() >= CODEX_PENDING_MAX {
                    self.codex_pending.pop_front();
                }
                self.codex_pending.push_back(screen);
            }
        }
        let discard = self.output.len().saturating_sub(RETAINED_BYTES);
        self.output.drain(..discard);
        self.start += discard as u64;
    }

    fn codex_offset(&self) -> usize {
        self.observed_offset()
            .max(usize::try_from(self.codex_frame.saturating_sub(self.start)).unwrap_or(usize::MAX))
    }

    /// Advances the observation watermark past all retained bytes and clears
    /// stale Codex state so post-attachment rescans never resurrect pre-attachment
    /// reports or leak pre-attachment screen text into excerpts.
    fn reset_codex_observation(&mut self, grace: bool) {
        let end = self.start + self.output.len() as u64;
        self.observed_from = end;
        self.claude_worked = false;
        self.codex_scanned_to = end;
        self.codex_status = None;
        self.codex_pending.clear();
        self.codex_grace_until = grace.then(|| Instant::now() + QUIET);
    }

    /// The retained bytes written since the last private attachment.
    fn observed(&self) -> &[u8] {
        &self.output[self.observed_offset()..]
    }

    fn observed_offset(&self) -> usize {
        usize::try_from(self.observed_from.saturating_sub(self.start))
            .unwrap_or(usize::MAX)
            .min(self.output.len())
    }

    fn is_changing(&self, now: Instant) -> bool {
        self.changed
            .is_some_and(|changed| now.duration_since(changed) < QUIET)
    }

    fn capture_unavailable(&self) -> Option<NotReady> {
        if self.operator.is_some() {
            Some(NotReady::Terminal(
                "operator_attached",
                "a local user is attached with exclusive input",
            ))
        } else if self.capture_paused {
            Some(NotReady::Terminal(
                "capture_paused",
                "output after a private attachment is not observed; resume capture first",
            ))
        } else {
            None
        }
    }

    fn available_bytes(&self) -> usize {
        let end = self.output.len();
        if self.closed || end == 0 {
            return end;
        }
        // A trailing UTF-8 sequence needs at most four bytes. Earlier malformed
        // bytes must not obscure an incomplete sequence at this boundary.
        let floor = end.saturating_sub(4);
        let mut start = end - 1;
        while start > floor && self.output[start] & 0xc0 == 0x80 {
            start -= 1;
        }
        if std::str::from_utf8(&self.output[start..end])
            .is_err_and(|error| error.error_len().is_none())
        {
            start
        } else {
            end
        }
    }

    fn page(&self, cursor: Option<u64>, limit: usize) -> Result<(Value, Option<u64>)> {
        let end = self.start + self.output.len() as u64;
        let cursor = cursor.unwrap_or(self.start);
        if cursor > end {
            return Err(page::Error::InvalidCursor.into());
        }
        let offset = usize::try_from(cursor.max(self.start) - self.start)
            .expect("cursor refers to retained bytes");
        let available = self.available_bytes().max(offset);
        let mut next = (offset + limit).min(available);
        // A valid UTF-8 character spans at most four bytes. A longer run of
        // continuation bytes is malformed and must still advance the cursor.
        let floor = next
            .saturating_sub(3)
            .max(offset + usize::from(next > offset));
        while next > floor
            && self
                .output
                .get(next)
                .is_some_and(|byte| byte & 0xc0 == 0x80)
        {
            next -= 1;
        }
        let position = (next < available || !self.closed).then_some(self.start + next as u64);
        Ok((
            json!({
                "output": String::from_utf8_lossy(&self.output[offset..next]),
                "truncated": cursor < self.start,
                "operator_attached": self.operator.is_some(),
                "capture_paused": self.capture_paused,
                "closed": self.closed,
            }),
            position,
        ))
    }
}

impl Terminal {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn screen_observer(&self) -> Option<&'static dyn TerminalScreen> {
        crate::features::agents::adapter(&self.kind)
            .ok()
            .and_then(AgentAdapter::terminal_screen)
    }

    fn cursor(&self, offset: u64) -> Result<String> {
        Ok(self
            .output_scope
            .encode(&Position::Keyset(offset.to_be_bytes().to_vec()))?)
    }

    /// Hub's reading of a live interactive terminal's state, or `None` while
    /// it is still changing. Other terminals are unknown.
    fn read_screen(&self, state: &State, now: Instant) -> Option<Screen> {
        if self.kind == "codex" {
            return codex_screen(state, now);
        }
        let Some(codec) = self.screen_observer() else {
            return Some(Screen::Unknown(NOT_OBSERVABLE));
        };
        let observed = state.observed();
        Some(match screen(codec, state, now) {
            Ok(()) => Screen::Idle {
                interrupted: codec.interrupted(observed),
            },
            Err(NotReady::Screen(TerminalBusy::Prompt)) => Screen::Attention {
                kind: codec.prompt_kind(observed),
                id: None,
                excerpt: codec.excerpt(observed),
            },
            Err(NotReady::Screen(TerminalBusy::Working)) => Screen::Working,
            Err(NotReady::Screen(TerminalBusy::Running)) => Screen::Running,
            Err(NotReady::Changing(_)) => return None,
            Err(NotReady::Screen(TerminalBusy::Unknown)) => Screen::Unknown("unrecognized_screen"),
            Err(NotReady::Terminal(name, _)) => Screen::Unknown(name),
        })
    }

    /// What a follower may learn: whether the terminal is open, what its
    /// latest screen shows with an `agent_terminal_read` cursor there, and
    /// the milestones `request` asks for. Observing writes nothing to the
    /// terminal.
    fn observation(&self, request: &Value, now: Instant) -> Result<Value> {
        let state = self.state();
        let observed = state.observed();
        let frame_offset = self.screen_observer().map_or_else(
            || {
                observed
                    .len()
                    .saturating_sub(4096)
                    .max(state.codex_offset().saturating_sub(state.observed_offset()))
            },
            |observer| observer.frame_start(observed),
        );
        let frame = state.start + (state.output.len() - observed.len() + frame_offset) as u64;
        let (screen, reason, excerpt) = match (state.closed, self.read_screen(&state, now)) {
            (true, _) => (None, None, None),
            (false, None) => (Some("working"), Some("output_active"), None),
            (false, Some(Screen::Idle { .. })) => (Some("idle"), None, None),
            (false, Some(Screen::Working | Screen::Running)) => (Some("working"), None, None),
            (false, Some(Screen::Attention { excerpt, .. })) => {
                (Some("attention"), None, Some(excerpt))
            }
            (false, Some(Screen::Unknown(reason))) => (Some("unknown"), Some(reason), None),
        };
        let journal = &state.journal;
        let mut observation = json!({
            "kind": self.kind,
            "workspace_id": self.workspace,
            "closed": state.closed,
            "sealed": state.sealed,
            "screen": screen,
            "terminal_cursor": self.cursor(frame)?,
            "epoch": journal.epoch(),
            "end": journal.end(),
        });
        if let Some(reason) = reason {
            observation["reason"] = json!(reason);
        }
        if let Some(excerpt) = excerpt {
            observation["excerpt"] = json!(excerpt);
        }
        // Inspection and replay can request the launch selection directly.
        if request["permission_mode"] == true
            && let Some(mode) = &self.permission_mode
        {
            mode.extend(&mut observation);
        }
        let invalid = |message: &str| Error::new("invalid_cursor", message);
        let since = if let Some(id) = request["since_id"].as_str() {
            journal.position(id).ok_or_else(|| {
                invalid("that milestone is no longer retained or belongs to another terminal; follow without since")
            })?
        } else if let Some(seq) = request["since"].as_u64() {
            if request["epoch"] != journal.epoch() || seq > journal.end() {
                return Err(invalid(
                    "that cursor belongs to another terminal owner; follow without since",
                ));
            }
            seq
        } else if request.get("since").is_some() {
            // An ended terminal's last prompt can no longer be answered.
            if let Some(pending) = journal
                .pending()
                .filter(|_| !state.closed && state.capture_unavailable().is_none())
            {
                observation["pending"] = pending.clone();
                // OSC may precede the actual question by several redraws.
                // Refresh only this live prompt, retaining its id and cursor.
                if screen == Some("attention") && state.codex_pending.is_empty() {
                    observation["pending"]["excerpt"] = observation["excerpt"].clone();
                }
            }
            journal.end()
        } else {
            return Ok(observation);
        };
        if let (Value::Object(observation), Value::Object(page)) =
            (&mut observation, journal.page(since))
        {
            observation.extend(page);
        }
        Ok(observation)
    }

    fn send(&self, kind: u8, bytes: &[u8]) -> Result<()> {
        if let Err(error) = write_frame(&self.stream, kind, bytes) {
            // A partial frame cannot be retried safely on this connection.
            let _ = self.stream.shutdown(Shutdown::Both);
            return Err(error.into());
        }
        Ok(())
    }
}

impl Sessions {
    fn sessions(&self) -> MutexGuard<'_, SessionsById> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn reserve(&self, key: SessionKey, digest: &str) -> Result<Option<Reservation<'_>>> {
        let mut sessions = self.sessions();
        if let Some(previous) = sessions.get(&key) {
            if previous.digest != digest {
                return Err(Error::new(
                    "request_id",
                    "terminal request ID was used with different inputs",
                ));
            }
            return if previous.session.is_some() {
                Ok(None)
            } else {
                Err(starting())
            };
        }
        if sessions.len() >= CLOSED_SESSION_SWEEP_THRESHOLD {
            sessions.retain(|_, slot| {
                slot.session.as_ref().is_none_or(|session| {
                    session
                        .terminal
                        .state
                        .try_lock()
                        .map_or(true, |state| !state.closed)
                })
            });
        }
        sessions.insert(
            key.clone(),
            Slot {
                digest: digest.to_owned(),
                session: None,
            },
        );
        Ok(Some(Reservation {
            sessions: self,
            key,
            published: false,
        }))
    }

    pub(crate) fn start(
        &self,
        root: &Path,
        input: &Start,
        cancelled: impl Fn() -> bool + Sync,
    ) -> Result<Value> {
        let launch = Launch::new(root, input)?;
        let key = (root.to_path_buf(), launch.id.clone());
        let permission_mode =
            if let Some(reservation) = self.reserve(key.clone(), &launch.digest)? {
                let (session, operator) = launch.open(cancelled)?;
                thread::Builder::new().spawn(move || operator.serve(None))?;
                // Read before publishing: a sweep may retire a slot whose
                // terminal has already closed.
                let mode = session.terminal.permission_mode.clone();
                reservation.publish(session);
                mode
            } else {
                // A replay reports the selection its live terminal launched with.
                self.sessions()
                    .get(&key)
                    .and_then(|slot| slot.session.as_ref()?.terminal.permission_mode.clone())
            };
        Ok(launch.result(permission_mode.as_ref()))
    }

    fn terminal(&self, root: &Path, id: &str) -> Result<Arc<Terminal>> {
        match self.sessions().get(&(root.to_path_buf(), id.to_owned())) {
            Some(slot) => slot
                .session
                .as_ref()
                .map(|session| Arc::clone(&session.terminal))
                .ok_or_else(starting),
            None => Err(Error::new(
                "terminal_missing",
                "this MCP connection does not own that terminal; use the starting connection for output, use agent_show in the terminal's workspace for the attach command, or follow milestones with agent_wait",
            )),
        }
    }

    /// Whether this connection started the terminal `id`.
    pub(crate) fn owns(&self, root: &Path, id: &str) -> bool {
        self.sessions()
            .contains_key(&(root.to_path_buf(), id.to_owned()))
    }

    /// The workspaces of this connection's live terminals, for notification.
    pub(crate) fn workspaces(&self) -> Vec<(PathBuf, String)> {
        let mut workspaces: Vec<_> = self
            .sessions()
            .iter()
            .filter_map(|((root, _), slot)| {
                let terminal = &slot.session.as_ref()?.terminal;
                (!terminal.state().closed).then(|| (root.clone(), terminal.workspace.clone()))
            })
            .collect();
        // Several terminals can share a workspace.
        workspaces.sort();
        workspaces.dedup();
        workspaces
    }

    /// Writes `prompt` into the terminal `id` as a new turn, only while its
    /// latest output shows the agent waiting for one. Reserves exclusive input
    /// before releasing the state lock so capture can drain during the write.
    pub(crate) fn message(&self, root: &Path, id: &str, prompt: &str) -> Result<Value> {
        let terminal = self.terminal(root, id)?;
        let Some(observer) = terminal.screen_observer() else {
            let mut error = Error::new(
                "agent_capability",
                format!(
                    "terminal_message: Hub cannot tell when a {} terminal is waiting for input; type into it with hub agent attach",
                    terminal.kind
                ),
            );
            error
                .context
                .insert("capability".into(), json!("terminal_message"));
            error.context.insert(
                "attach_command".into(),
                json!(crate::features::agents::attach_command(root, id)),
            );
            return Err(error);
        };
        if prompt.len() > MESSAGE_BYTES {
            return Err(Error::new(
                "invalid_arguments",
                format!("a terminal message holds at most {MESSAGE_BYTES} bytes"),
            ));
        }
        let Some(bytes) = observer.submission(prompt) else {
            return Err(Error::new(
                "invalid_arguments",
                "a terminal message needs text and may contain no control characters other than newlines and tabs",
            ));
        };
        let at_prompt = matches!(
            screen(observer, &terminal.state(), Instant::now()),
            Err(NotReady::Screen(TerminalBusy::Prompt))
        );
        // Ordinary input must not depend on project configuration. Recheck
        // readiness after loading, and refuse a newly appeared prompt until
        // a retry can read its setting outside the terminal lock.
        let block_on_prompt = if at_prompt {
            block_on_prompt(&terminal.checkout, terminal.config.as_deref())?
        } else {
            true
        };
        {
            let mut state = terminal.state();
            busy(observer, &state, Instant::now(), block_on_prompt)?;
            state.delivering = true;
        }
        let sent = terminal.send(DATA, &bytes);
        {
            let mut state = terminal.state();
            state.changed = Some(Instant::now());
            state.delivering = false;
        }
        // A write error can leave a partial frame, so the outcome is unknown.
        sent.map_err(|_| {
            Error::new(
                "agent_outcome_unknown",
                "the terminal write failed; read the terminal before sending again",
            )
        })?;
        Ok(json!({
            "outcome": "delivered",
            "kind": terminal.kind,
            "workspace_id": terminal.workspace,
            "execution": id,
            "bytes": prompt.len(),
        }))
    }

    pub(crate) fn read(&self, root: &Path, id: &str, arguments: &Value) -> Result<Value> {
        let terminal = self.terminal(root, id).map_err(|mut error| {
            // Give a same-project observer a handoff for a known terminal
            // without opening the starting connection's capture buffer.
            if error.code == "terminal_missing"
                && let Ok(registry) = storage::Store::snapshot(root)
                && let Some(execution) = crate::features::agents::read::live_terminal(&registry, id)
            {
                error
                    .context
                    .insert("workspace_id".into(), json!(execution.workspace_id));
                if crate::features::agents::read::is_relayed_execution(&registry, execution) {
                    error.message = crate::features::agents::RELAY_OBSERVATION_HINT.into();
                } else {
                    error.context.insert(
                        "attach_command".into(),
                        json!(crate::features::agents::attach_command(root, id)),
                    );
                }
            }
            error
        })?;
        let request = page::Request::from_mcp_units(arguments, TERMINAL_PAGE_LIMITS)?;
        let limit = request.limit.get();
        if limit < TERMINAL_PAGE_MIN {
            return Err(Error::new(
                "invalid_arguments",
                "terminal read limit must be at least four bytes",
            ));
        }
        let cursor = match request
            .cursor
            .as_deref()
            .map(|cursor| terminal.output_scope.decode(cursor))
            .transpose()?
        {
            Some(Position::Keyset(bytes)) => Some(u64::from_be_bytes(
                bytes.try_into().map_err(|_| page::Error::InvalidCursor)?,
            )),
            None => None,
            Some(_) => return Err(page::Error::InvalidCursor.into()),
        };
        let (mut page, position) = terminal.state().page(
            cursor,
            usize::try_from(limit).expect("bounded terminal page limit"),
        )?;
        let cursor = position.map(|offset| terminal.cursor(offset)).transpose()?;
        page["next_cursor"] = json!(cursor);
        if page["closed"] == false {
            let attach = crate::features::agents::attach_command(root, id);
            if page["capture_paused"] == true && page["operator_attached"] == false {
                page["resume_capture_command"] = json!(format!("{attach} --resume-capture"));
            }
            page["attach_command"] = json!(attach);
        } else if let Some(status) = execution_exit_status(root, id) {
            page["exit_status"] = json!(status);
        }
        Ok(page)
    }
}

/// The ended execution's exit status, once the manager records it.
fn execution_exit_status(root: &Path, execution: &str) -> Option<u8> {
    let view = owned::execution(root, execution).ok()?;
    super::terminal_phase(&view["execution"]).then(|| super::exit_status(&view))
}

fn settle_trace(root: &Path, trace: crate::features::tracing::Capture) {
    use crate::features::reporting::Outcome;
    let outcome = match owned::execution(root, trace.session_id())
        .ok()
        .as_ref()
        .and_then(|view| view["execution"]["phase"].as_str())
    {
        Some("succeeded") => Outcome::Completed,
        Some("failed") => Outcome::Failed,
        Some("cancelled") => Outcome::Cancelled,
        _ => Outcome::Interrupted,
    };
    if let Err(error) = trace.settle(outcome) {
        eprintln!("hub: agent terminal trace incomplete ({})", error.code);
    }
}

/// Why a live terminal's observed output does not show it idle and settled.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum NotReady {
    /// The terminal itself is not observable now: a state name and its
    /// explanation.
    Terminal(&'static str, &'static str),
    /// Output arrived, or a message was delivered, within `QUIET`.
    Changing(&'static str),
    /// The settled screen shows the agent busy.
    Screen(TerminalBusy),
}

impl NotReady {
    fn state(self) -> &'static str {
        match self {
            Self::Terminal(state, _) => state,
            Self::Changing(_) => "output_active",
            Self::Screen(busy) => busy.state(),
        }
    }
}

fn codex_status_screen(status: &codex::terminal::Status, observed: &[u8]) -> Screen {
    match status {
        codex::terminal::Status::Working => Screen::Working,
        codex::terminal::Status::Idle => Screen::Idle { interrupted: false },
        codex::terminal::Status::Blocked { kind, id } => Screen::Attention {
            kind,
            id: id.clone(),
            excerpt: {
                let text = codex::terminal::excerpt(observed, id.as_deref());
                if *kind == "approval"
                    && (text.is_empty()
                        || Some(text.as_str()) == id.as_deref()
                        || !text.lines().any(|line| {
                            line.contains('?')
                                || line.trim_start().starts_with("1.")
                                || line.trim_start().starts_with('$')
                        }))
                {
                    "Approval prompt unknown. Attach to the terminal to inspect and answer it."
                        .into()
                } else {
                    text
                }
            },
        },
    }
}

/// Judges a live Codex terminal from its latest observed OSC 7501 report.
fn codex_screen(state: &State, now: Instant) -> Option<Screen> {
    if let Some(reason) = state.capture_unavailable() {
        return Some(Screen::Unknown(reason.state()));
    }
    match &state.codex_status {
        Some(status) => Some(codex_status_screen(
            status,
            &state.output[state.codex_offset()..],
        )),
        None if state.codex_grace_until.is_some_and(|until| now < until) => None,
        None => Some(Screen::Unknown(NOT_OBSERVABLE)),
    }
}

/// Judges a live observable terminal's latest screen.
fn screen(
    observer: &dyn TerminalScreen,
    state: &State,
    now: Instant,
) -> std::result::Result<(), NotReady> {
    if let Some(reason) = state.capture_unavailable() {
        return Err(reason);
    }
    if state.delivering {
        return Err(NotReady::Changing("a message is still being delivered"));
    }
    let ready = observer.input_ready(state.observed(), state.running);
    // An interactive spinner redraws continuously while a turn runs, so
    // the screen rarely settles then; its running turn is enough.
    if !matches!(ready, Err(TerminalBusy::Working | TerminalBusy::Running))
        && state.is_changing(now)
    {
        Err(NotReady::Changing("the terminal screen is still changing"))
    } else {
        ready.map_err(NotReady::Screen)
    }
}

/// Reads the project's `agent_input.block_on_prompt`; unset or no configuration allows prompt input.
fn block_on_prompt(checkout: &Path, selected: Option<&Path>) -> Result<bool> {
    use crate::features::configuration;
    if !configuration::location::configured(checkout, selected) {
        return Ok(false);
    }
    let config = configuration::load_at(checkout, selected, &BTreeMap::default())
        .map_err(|error| Error::new("agent_input_config", error.to_string()))?;
    Ok(config.recipe.agent_input.block_on_prompt)
}

/// Refuses unless the terminal's observed output shows it idle and settled,
/// or waiting at a prompt that `block_on_prompt` leaves open.
fn busy(
    observer: &dyn TerminalScreen,
    state: &State,
    now: Instant,
    block_on_prompt: bool,
) -> Result<()> {
    const READ: &str = "Read it with agent_terminal_read and retry later";
    const WAIT: &str = "To reach it, wait with agent_wait and states [\"idle\"], then retry, or add a task note with task_note_add, which reaches an agent that follows its task";
    const READ_OR_WAIT: &str = "Read it with agent_terminal_read. If a turn is running, wait with agent_wait and states [\"idle\"], then retry, or add a task note with task_note_add, which reaches an agent that follows its task";
    if state.closed {
        return Err(Error::new("agent_stopped", "the agent terminal has ended"));
    }
    let Err(reason) = screen(observer, state, now) else {
        return Ok(());
    };
    if reason == NotReady::Screen(TerminalBusy::Prompt) && !block_on_prompt {
        return Ok(());
    }
    let (message, next) = match reason {
        NotReady::Terminal(_, message) | NotReady::Changing(message) => (message, READ),
        NotReady::Screen(busy) => (
            busy.message(),
            match busy {
                TerminalBusy::Prompt => READ,
                TerminalBusy::Working | TerminalBusy::Running => WAIT,
                TerminalBusy::Unknown => READ_OR_WAIT,
            },
        ),
    };
    let mut error = Error::new("agent_busy", format!("{message}; nothing was sent. {next}"));
    error.context.insert("state".into(), json!(reason.state()));
    Err(error)
}

fn starting() -> Error {
    Error::new(
        "terminal_starting",
        "terminal admission is in progress; retry with the same request ID",
    )
}

fn installed_program(name: &str) -> Result<String> {
    use crate::execution::process::plan::executable_receipt;

    let path = std::env::var_os("PATH").unwrap_or_default();
    let program = std::env::split_paths(&path)
        .filter(|directory| directory.is_absolute())
        .find_map(|directory| executable_receipt(&directory.join(name)).ok())
        .ok_or_else(|| {
            Error::new(
                "runtime_executable",
                format!("Install {name} or make it available on Hub's PATH, then retry"),
            )
        })?;
    program
        .path
        .into_os_string()
        .into_string()
        .map_err(|_| Error::new("runtime_executable", "installed agent path is not UTF-8"))
}

fn capture(terminal: &Terminal) {
    while let Ok(Some((DATA, bytes))) = read_frame(&terminal.stream) {
        let mut state = terminal.state();
        if let Some(operator) = &state.operator {
            if write_frame(operator.as_ref(), DATA, &bytes).is_err() {
                let _ = operator.shutdown(Shutdown::Both);
            }
        } else if !state.capture_paused {
            state.append(&terminal.kind, &bytes);
        }
    }
    let mut state = terminal.state();
    state.closed = true;
    if let Some(operator) = &state.operator {
        let _ = operator.shutdown(Shutdown::Both);
    }
}

/// Screens to feed into `ScreenWatch` on one `track()` poll, preserving fast
/// transitions that arrived between polls.
fn collect_screens(terminal: &Terminal, state: &mut State, now: Instant) -> Vec<Screen> {
    let mut screens_to_apply = Vec::new();
    if terminal.kind == "codex" && state.capture_unavailable().is_none() {
        screens_to_apply.extend(state.codex_pending.drain(..));
        if let Some(last @ Screen::Attention { .. }) = screens_to_apply.last_mut()
            && let Some(live @ Screen::Attention { .. }) = terminal.read_screen(state, now)
        {
            *last = live;
        }
    } else if terminal.screen_observer().is_some()
        && state.capture_unavailable().is_none()
        && !state.closed
    {
        let saw_working = std::mem::take(&mut state.claude_worked);
        let current = terminal.read_screen(state, now);
        // Preserve any observed Working frame before Idle, Attention, or
        // Unknown so prompt resolution and turn start are never lost if a
        // later redraw arrives before the poll.
        if saw_working {
            screens_to_apply.push(Screen::Working);
        }
        if let Some(screen) = current
            && !(saw_working && matches!(screen, Screen::Working | Screen::Running))
        {
            screens_to_apply.push(screen);
        }
        return screens_to_apply;
    }
    if screens_to_apply.is_empty()
        && !state.closed
        && let Some(screen) = terminal.read_screen(state, now)
    {
        screens_to_apply.push(screen);
    }
    screens_to_apply
}

/// Journals the terminal's screen and workspace task milestones every poll
/// until it closes, then the task's last changes, and seals the journal.
fn track(root: &Path, terminal: &Terminal, mut task: Option<TaskWatch>) {
    use crate::features::agents::wait::POLL;
    let mut screens = ScreenWatch::default();
    loop {
        thread::sleep(POLL);
        let closed = {
            let mut state = terminal.state();
            if terminal_turn_observable(&terminal.kind) {
                for screen in collect_screens(terminal, &mut state, Instant::now()) {
                    for event in screens.update(screen) {
                        state.journal.push(event);
                    }
                }
            }
            state.closed
        };
        let events = task_changes(root, terminal, &mut task);
        let mut state = terminal.state();
        for event in events {
            state.journal.push(event);
        }
        if closed {
            state.sealed = true;
            return;
        }
    }
}

/// The task milestones since the last poll, reading the task only when its
/// saved revision moved. An unreadable task yields none this poll.
fn task_changes(root: &Path, terminal: &Terminal, task: &mut Option<TaskWatch>) -> Vec<Event> {
    let Ok(state) = storage::Store::snapshot(root) else {
        return Vec::new();
    };
    let revision = state
        .planning
        .get(&terminal.workspace)
        .map_or(0, |planning| planning.revision);
    if task.as_ref().is_some_and(|watch| watch.seen() >= revision) {
        return Vec::new();
    }
    let Some(document) = load_task(root, &state, &terminal.workspace) else {
        return Vec::new();
    };
    let execution = terminal.state().journal.execution().to_owned();
    if let Some(watch) = task {
        watch.changes(&document, &execution)
    } else {
        *task = Some(TaskWatch::new(&document));
        Vec::new()
    }
}

/// The workspace's task document, or `None` when it cannot be read.
fn load_task(
    root: &Path,
    state: &model::Registry,
    workspace: &str,
) -> Option<crate::features::task::model::Document> {
    let registered = state.workspaces.get(workspace)?;
    crate::features::task::storage::load(root, state, registered).ok()
}

fn serve_operator(
    terminal: &Terminal,
    listener: &UnixListener,
    closed: &UnixStream,
    replay_digest: Option<&str>,
) {
    let mut watched = [
        PollFd::new(closed.as_fd(), PollFlags::POLLIN),
        PollFd::new(listener.as_fd(), PollFlags::POLLIN),
    ];
    thread::scope(|scope| {
        while !terminal.state().closed {
            match poll(&mut watched, PollTimeout::NONE) {
                Ok(_)
                    if watched[0]
                        .revents()
                        .is_some_and(|events| !events.is_empty()) =>
                {
                    break;
                }
                Ok(_) => {}
                Err(Errno::EINTR) => continue,
                Err(_) => break,
            }
            match listener.accept() {
                Ok((stream, _)) => {
                    if canonic_process_kit::endpoint::check_peer(&stream).is_ok()
                        && let Ok(Some(operator)) = handshake(terminal, stream, replay_digest)
                    {
                        // The attachment relays input on its own thread, so
                        // observers are answered while someone is attached.
                        let attached = Arc::clone(&operator);
                        if thread::Builder::new()
                            .spawn_scoped(scope, move || relay_input(terminal, &attached))
                            .is_err()
                        {
                            end_attachment(terminal, &operator);
                        }
                    }
                }
                Err(error) if accept_retryable(&error) => {}
                Err(_) => break,
            }
        }
    });
}

/// Whether a failed nonblocking `accept` leaves the listener usable: nothing
/// pending, a signal, or a peer that gave up before being accepted.
fn accept_retryable(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted | io::ErrorKind::ConnectionAborted
    )
}

fn connect_operator(path: &Path, missing: &str) -> Result<UnixStream> {
    let stream = loop {
        let error = match UnixStream::connect(path) {
            Ok(stream) => break stream,
            Err(error) => error,
        };
        match error.kind() {
            io::ErrorKind::Interrupted => {}
            io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused => {
                return Err(Error::new("terminal_missing", missing));
            }
            io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut => {
                return Err(Error::new(
                    "terminal_busy",
                    "the terminal owner did not answer in time",
                ));
            }
            io::ErrorKind::PermissionDenied => {
                // Keep terminal-socket recovery specific here; do not set
                // `manager_access_denied`, which appends manager/task advice.
                return Err(Error::new(
                    "io_error",
                    format!(
                        "OS denied access to the Hub agent terminal socket before connecting: {error}. Follow milestones with MCP agent_wait or retry from a terminal with access to Hub sockets."
                    ),
                ));
            }
            _ => {
                return Err(Error::new(
                    "io_error",
                    format!("could not connect to the agent terminal socket: {error}"),
                ));
            }
        }
    };
    canonic_process_kit::endpoint::check_peer(&stream)
        .map_err(|_| Error::new("terminal_peer", "could not verify the terminal owner"))?;
    Ok(stream)
}

fn replay(path: &Path, digest: &str) -> Result<()> {
    let stream = connect_operator(path, "the previous terminal owner is unavailable")?;
    stream.set_read_timeout(Some(HANDSHAKE_TIMEOUT))?;
    stream.set_write_timeout(Some(WRITE_TIMEOUT))?;
    let reply = write_frame(&stream, REPLAY, digest.as_bytes()).and_then(|()| read_frame(&stream));
    match reply {
        Ok(Some((REPLAY, value))) if value == b"same" => Ok(()),
        Ok(Some((REPLAY, value))) if value == b"different" => Err(Error::new(
            "request_id",
            "execution ID already names a different terminal request",
        )),
        Ok(None) => Err(Error::new(
            "terminal_missing",
            "the previous terminal owner is unavailable",
        )),
        Ok(Some(_)) => Err(Error::new(
            "protocol_frame",
            "invalid terminal replay response",
        )),
        Err(error)
            if matches!(
                error.kind(),
                io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock
            ) =>
        {
            Err(Error::new(
                "terminal_busy",
                "terminal admission or attachment is in progress; retry with the same request ID after it finishes",
            ))
        }
        Err(error)
            if matches!(
                error.kind(),
                io::ErrorKind::BrokenPipe
                    | io::ErrorKind::ConnectionReset
                    | io::ErrorKind::UnexpectedEof
            ) =>
        {
            Err(Error::new(
                "terminal_missing",
                "the previous terminal owner is unavailable",
            ))
        }
        Err(error) => Err(error.into()),
    }
}

fn relay_operator(
    terminal: &Terminal,
    stream: UnixStream,
    replay_digest: Option<&str>,
) -> Result<()> {
    if let Some(operator) = handshake(terminal, stream, replay_digest)? {
        relay_input(terminal, &operator);
    }
    Ok(())
}

/// Answers one local client: a replay check, an observation, resumed capture
/// or a refusal, or else starts its exclusive attachment and returns it.
fn handshake(
    terminal: &Terminal,
    stream: UnixStream,
    replay_digest: Option<&str>,
) -> Result<Option<Arc<UnixStream>>> {
    // Accepted sockets can inherit the listener's nonblocking mode on macOS.
    stream.set_nonblocking(false)?;
    stream.set_write_timeout(Some(WRITE_TIMEOUT))?;
    stream.set_read_timeout(Some(HANDSHAKE_TIMEOUT))?;
    let Some((mode, payload)) = read_frame(&stream)? else {
        return Ok(None);
    };
    // After exit, only followers and the first CLI attachment can drain it.
    if !matches!(mode, OBSERVE | ATTACH_STARTED) && terminal.state().closed {
        return Ok(None);
    }
    if mode == REPLAY {
        let same = replay_digest.is_some_and(|digest| digest.as_bytes() == payload);
        write_frame(&stream, REPLAY, if same { b"same" } else { b"different" })?;
        return Ok(None);
    }
    if mode == OBSERVE {
        // An empty request asks for the state alone.
        let request = if payload.is_empty() {
            Ok(json!({}))
        } else {
            serde_json::from_slice::<Value>(&payload).map_err(Error::from)
        };
        let reply = request.and_then(|request| terminal.observation(&request, Instant::now()));
        write_frame(&stream, OBSERVE, &serde_json::to_vec(&reply)?)?;
        return Ok(None);
    }
    if !payload.is_empty() || !matches!(mode, ATTACH | ATTACH_STARTED | RESUME_CAPTURE) {
        return Ok(None);
    }
    stream.set_read_timeout(None)?;
    let stream = Arc::new(stream);
    let mut state = terminal.state();
    if state.closed && mode == ATTACH_STARTED {
        write_frame(stream.as_ref(), ATTACHED, b"closed")?;
        if !state.output.is_empty() {
            write_frame(stream.as_ref(), DATA, &state.output)?;
        }
        return Ok(None);
    }
    // One attachment at a time holds the keyboard.
    if state.closed || state.delivering || state.operator.is_some() {
        return Ok(None);
    }
    write_frame(stream.as_ref(), ATTACHED, &[])?;
    if mode == RESUME_CAPTURE {
        if state.capture_paused {
            state.capture_paused = false;
            state.reset_codex_observation(true);
            let size = state.attached_size;
            drop(state);
            refresh_screen(terminal, size)?;
        }
        return Ok(None);
    }
    // Only the MCP connection keeps capture paused after a private attachment.
    state.capture_paused = replay_digest.is_none();
    // An incomplete public suffix cannot continue across a private gap.
    let available = state.available_bytes();
    state.output.truncate(available);
    if !state.output.is_empty() {
        write_frame(stream.as_ref(), DATA, &state.output)?;
    }
    // Reports the attachment receives are not observed; advance observed_from
    // too so CLI terminals (which resume capture automatically on detach)
    // cannot rescan pre-attachment reports or leak pre-attachment excerpts.
    state.running = false;
    state.reset_codex_observation(false);
    state.operator = Some(Arc::clone(&stream));
    Ok(Some(stream))
}

/// Relays an attachment's keyboard and resize frames until it detaches.
fn relay_input(terminal: &Terminal, stream: &UnixStream) {
    while let Ok(Some((kind, bytes))) = read_frame(stream) {
        if kind == RESUME_CAPTURE && bytes.is_empty() {
            terminal.state().capture_paused = false;
            break;
        }
        if kind == RESIZE {
            terminal.state().attached_size = bytes.as_slice().try_into().ok();
        }
        if !matches!(kind, DATA | RESIZE) || terminal.send(kind, &bytes).is_err() {
            break;
        }
    }
    end_attachment(terminal, stream);
}

// Trigger a fresh Claude frame without typing into an unknown prompt. Wait
// briefly for the child to observe the first SIGWINCH before restoring the
// operator's size so the kernel or TUI does not coalesce both into a no-op.
fn refresh_screen(terminal: &Terminal, size: Option<[u8; 4]>) -> Result<()> {
    if terminal.kind == "claude"
        && let Some([a, b, c, d]) = size
    {
        let rows = u16::from_be_bytes([a, b]);
        let cols = u16::from_be_bytes([c, d]);
        let alternate = if rows > 1 { rows - 1 } else { 2 };
        let before = terminal.state().changed;
        terminal.send(RESIZE, &resize(alternate, cols))?;
        let deadline = Instant::now() + Duration::from_millis(150);
        while Instant::now() < deadline {
            if terminal.state().changed != before {
                break;
            }
            thread::sleep(Duration::from_millis(10));
        }
        terminal.send(RESIZE, &resize(rows, cols))?;
    }
    Ok(())
}

fn end_attachment(terminal: &Terminal, stream: &UnixStream) {
    let _ = stream.shutdown(Shutdown::Both);
    let mut state = terminal.state();
    state.operator = None;
    if !state.capture_paused && terminal.kind == "claude" {
        let size = state.attached_size;
        drop(state);
        let _ = refresh_screen(terminal, size);
    } else if !state.capture_paused && terminal.kind == "codex" {
        state.codex_grace_until = Some(Instant::now() + QUIET);
    }
}

/// Observes the terminal `id` through its owner's local endpoint, the one
/// `hub agent attach` uses, with the milestones `request` asks for. It needs
/// no MCP connection and writes nothing to the terminal. A missing endpoint
/// means the terminal and its owner ended. The owner has at most `window`,
/// and never more than the handshake timeout, to answer.
pub(crate) fn observe(root: &Path, id: &str, request: &Value, window: Duration) -> Result<Value> {
    observe_at(&socket_path(root, id)?, request, window)
}

/// Reads a live owner's launch selection without probing the checkout again.
pub(crate) fn report_permission_mode(root: &Path, id: &str, report: &mut Value) {
    if let Ok(path) = socket_path(root, id) {
        permission_observation::read(&path, permission_observation::TIMEOUT, report);
    }
}

fn observe_at(path: &Path, request: &Value, window: Duration) -> Result<Value> {
    let missing = || Error::new("terminal_missing", "the agent terminal is unavailable");
    let stream = connect_operator(path, "the agent terminal is unavailable")?;
    stream.set_read_timeout(Some(
        window.clamp(Duration::from_millis(1), HANDSHAKE_TIMEOUT),
    ))?;
    stream.set_write_timeout(Some(WRITE_TIMEOUT))?;
    let reply = write_frame(&stream, OBSERVE, &serde_json::to_vec(request)?)
        .and_then(|()| read_frame(&stream));
    match reply {
        Ok(Some((OBSERVE, observation))) => serde_json::from_slice::<Result<Value>>(&observation)?,
        Ok(_) if !path.exists() => Err(missing()),
        // An owner from an earlier Hub closes requests it does not know.
        Ok(_) => Err(Error::new(
            "agent_capability",
            "this agent terminal's owner predates agent wait; restart the agent with this Hub version to wait on it",
        )),
        Err(error)
            if matches!(
                error.kind(),
                io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock
            ) =>
        {
            Err(Error::new(
                "terminal_busy",
                "the terminal owner did not answer in time",
            ))
        }
        Err(error)
            if matches!(
                error.kind(),
                io::ErrorKind::BrokenPipe
                    | io::ErrorKind::ConnectionReset
                    | io::ErrorKind::UnexpectedEof
            ) =>
        {
            Err(missing())
        }
        Err(error) => Err(error.into()),
    }
}

struct Listener {
    socket: UnixListener,
    path: PathBuf,
}

impl Listener {
    fn bind(path: PathBuf) -> Result<Self> {
        let socket = UnixListener::bind(&path).map_err(|error| {
            if error.kind() == io::ErrorKind::AddrInUse {
                Error::new(
                    "terminal_occupied",
                    "a terminal already uses this execution ID",
                )
            } else {
                error.into()
            }
        })?;
        let listener = Self { socket, path };
        std::fs::set_permissions(&listener.path, std::fs::Permissions::from_mode(0o600))?;
        listener.socket.set_nonblocking(true)?;
        Ok(listener)
    }
}

impl Drop for Listener {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

fn socket_path(root: &Path, id: &str) -> Result<PathBuf> {
    if !model::valid_id(id) {
        return Err(Error::new(
            "request_id",
            "expected a 32-digit lowercase hexadecimal execution ID",
        ));
    }
    let path = project::endpoints(root)?.join("a").join(id);
    if path.as_os_str().len() > 100 {
        return Err(Error::new(
            "socket_path",
            "the account's Hub directory is too long for an agent terminal socket",
        ));
    }
    Ok(path)
}

/// The local operator shares the same PTY. Ending this view leaves its owner in place.
pub(crate) fn attach(root: &Path, id: &str, resume_capture: bool) -> Result<u8> {
    attach_mode(
        root,
        id,
        if resume_capture {
            RESUME_CAPTURE
        } else {
            ATTACH
        },
    )
}

pub(crate) fn attach_started(root: &Path, id: &str) -> Result<u8> {
    attach_mode(root, id, ATTACH_STARTED)
}

fn attach_mode(root: &Path, id: &str, mode: u8) -> Result<u8> {
    if !(io::stdin().is_terminal() && io::stdout().is_terminal()) {
        return Err(Error::new(
            "terminal_required",
            "run hub agent attach in an interactive terminal",
        ));
    }
    let path = socket_path(root, id)?;
    let (stream, payload) = connect_attachment(&path, mode).map_err(|error| {
        if error.code == "terminal_missing"
            && crate::features::agents::read::is_relayed_execution_at(root, id)
        {
            return Error::new(
                "terminal_attach",
                crate::features::agents::RELAY_OBSERVATION_HINT,
            );
        }
        error
    })?;
    if mode == RESUME_CAPTURE {
        return Ok(0);
    }
    stream
        .set_read_timeout(None)
        .map_err(|error| attach_error("clear attachment deadline", &error))?;
    let raw = RawMode::enter();
    if raw.0.is_none() {
        return Err(Error::new(
            "terminal_attach",
            "could not enable keyboard input in raw mode; attach from an interactive terminal",
        ));
    }
    let (focus, pending, late) = focus::Mode::capture(raw.0.is_some())
        .map_err(|error| attach_error("capture terminal focus mode", &error))?;
    let signals = relay::Signals::register()?;
    let size = window();
    if payload != b"closed"
        && let Err(error) = write_frame(&stream, RESIZE, &resize(size.rows, size.cols))
        && !(mode == ATTACH_STARTED
            && matches!(
                error.kind(),
                io::ErrorKind::BrokenPipe | io::ErrorKind::ConnectionReset
            ))
    {
        // A first turn can exit between its attachment acknowledgement and resize.
        // Drain its already-buffered output and inspect the committed outcome.
        return Err(attach_error("send terminal size", &error));
    }
    let status = relay::run(
        stream,
        &pending,
        (late, false),
        &signals,
        Some(DETACH_KEY),
        |_| Ok(()),
    )?;
    drop(focus);
    drop(raw);
    if mode == ATTACH_STARTED
        && status.is_none()
        && !observe(root, id, &json!({}), HANDSHAKE_TIMEOUT)
            .is_ok_and(|page| page["closed"] == false)
    {
        return started_exit_status(root, id, &signals);
    }
    Ok(status.unwrap_or(0))
}

fn attach_error(step: &str, error: &io::Error) -> Error {
    Error::new("terminal_attach", format!("{step}: {error}"))
}

fn connect_attachment(path: &Path, mode: u8) -> Result<(UnixStream, Vec<u8>)> {
    let stream = connect_operator(path, "the agent terminal is unavailable")?;
    stream
        .set_read_timeout(Some(HANDSHAKE_TIMEOUT))
        .map_err(|error| attach_error("set attachment deadline", &error))?;
    write_frame(&stream, mode, &[]).map_err(|error| attach_error("request attachment", &error))?;
    let Ok(Some((ATTACHED, payload))) = read_frame(&stream) else {
        if mode == ATTACH_STARTED {
            // A retained owner from an older binary only understands ATTACH.
            // Retrying attachment changes no launch inputs and starts no execution.
            return connect_attachment(path, ATTACH);
        }
        return Err(match observe_at(path, &json!({}), HANDSHAKE_TIMEOUT) {
            Err(error) if error.code == "agent_capability" => {
                Error::new("terminal_attach", error.message)
            }
            Ok(observed) if observed["closed"] == true => {
                Error::new("terminal_missing", "the agent terminal is unavailable")
            }
            Ok(observed) if observed["reason"] == "operator_attached" => Error::new(
                "terminal_attach",
                "another operator is already attached to this terminal; detach there and retry",
            ),
            Ok(observed) if observed["reason"] == "output_active" => Error::new(
                "terminal_attach",
                "the terminal input is busy delivering a message; retry when idle",
            ),
            _ => Error::new(
                "terminal_attach",
                "the terminal closed or its input is busy; retry when idle",
            ),
        });
    };
    Ok((stream, payload))
}

fn started_exit_status(root: &Path, id: &str, signals: &relay::Signals) -> Result<u8> {
    let deadline = Instant::now() + owned::OUTCOME_LIMIT;
    loop {
        if let Some(status) = signals.status().or_else(|| execution_exit_status(root, id)) {
            return Ok(status);
        }
        if Instant::now() >= deadline {
            return Err(Error::new(
                "cleanup_pending",
                format!(
                    "agent exited; inspect hub process list --json for execution {id}'s outcome"
                ),
            ));
        }
        thread::sleep(Duration::from_millis(20));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nix::sys::socket::{setsockopt, sockopt::SndBuf};
    use std::io::Read;

    #[test]
    fn first_cli_attachment_accepts_an_older_owners_protocol() {
        let temp = tempfile::tempdir_in("/tmp").unwrap();
        let path = temp.path().join("owner.sock");
        let listener = UnixListener::bind(&path).unwrap();
        thread::scope(|scope| {
            scope.spawn(|| {
                for mode in [ATTACH_STARTED, ATTACH] {
                    let mut ready = [PollFd::new(listener.as_fd(), PollFlags::POLLIN)];
                    assert!(
                        poll(
                            &mut ready,
                            PollTimeout::try_from(HANDSHAKE_TIMEOUT).unwrap()
                        )
                        .unwrap()
                            > 0
                    );
                    let (stream, _) = listener.accept().unwrap();
                    stream.set_read_timeout(Some(HANDSHAKE_TIMEOUT)).unwrap();
                    assert_eq!(read_frame(&stream).unwrap(), Some((mode, Vec::new())));
                    if mode == ATTACH {
                        write_frame(&stream, ATTACHED, &[]).unwrap();
                    }
                }
            });
            let (_stream, payload) = connect_attachment(&path, ATTACH_STARTED).unwrap();
            assert_eq!(payload, Vec::<u8>::new());
        });
    }

    #[test]
    fn first_cli_attachment_drains_a_terminal_that_already_exited() {
        let (stream, _peer) = UnixStream::pair().unwrap();
        let terminal = Terminal {
            state: Mutex::new(State {
                closed: true,
                output: b"finished\n".to_vec(),
                ..State::default()
            }),
            stream,
            output_scope: crate::features::pagination::scope("agent_terminal_read", &"ended")
                .unwrap(),
            workspace: "acme".into(),
            kind: "claude".into(),
            checkout: "fixture".into(),
            config: None,
            permission_mode: None,
        };
        for mode in [ATTACH_STARTED, ATTACH, RESUME_CAPTURE] {
            let (client, owner) = UnixStream::pair().unwrap();
            client.set_read_timeout(Some(HANDSHAKE_TIMEOUT)).unwrap();
            thread::scope(|scope| {
                scope.spawn(|| relay_operator(&terminal, owner, Some("digest")).unwrap());
                write_frame(&client, mode, &[]).unwrap();
                if mode == ATTACH_STARTED {
                    assert_eq!(
                        read_frame(&client).unwrap(),
                        Some((ATTACHED, b"closed".to_vec()))
                    );
                    assert_eq!(
                        read_frame(&client).unwrap(),
                        Some((DATA, b"finished\n".to_vec()))
                    );
                }
                assert_eq!(read_frame(&client).unwrap(), None);
            });
        }
    }

    #[test]
    fn launch_without_presets_keeps_the_legacy_host_replay_digest() {
        let root = Path::new("/tmp/fixture");
        let input = Start {
            workspace: "acme".into(),
            kind: "claude".into(),
            model: None,
            prompt: None,
            request_id: Some("cccccccccccccccccccccccccccccccc".into()),
            config: None,
            tags: crate::features::tracing::Tags::default(),
        };
        let legacy = crate::interface::hash::digest(
            &serde_json::to_vec(&json!(["acme", "claude", null, ["claude"], null, null])).unwrap(),
        );
        assert_eq!(Launch::new(root, &input).unwrap().digest, legacy);
    }

    #[test]
    fn terminal_reservation_allows_other_reads_and_releases_failed_starts() {
        let sessions = Sessions::default();
        let root = Path::new("fixture");
        let (stream, _peer) = UnixStream::pair().unwrap();
        let (owner, _owner_peer) = UnixStream::pair().unwrap();
        let terminal = Arc::new(Terminal {
            state: Mutex::default(),
            stream,
            output_scope: crate::features::pagination::scope("agent_terminal_read", &"first")
                .unwrap(),
            workspace: String::new(),
            kind: "claude".into(),
            checkout: "fixture".into(),
            config: None,
            permission_mode: None,
        });
        terminal.state().append("claude", b"existing output");
        sessions
            .reserve((root.into(), "first".into()), "first")
            .unwrap()
            .unwrap()
            .publish(Session {
                terminal,
                _owner: owner,
            });
        let key = (root.into(), "second".into());
        let pending = sessions.reserve(key.clone(), "second").unwrap().unwrap();
        assert!(
            matches!(sessions.reserve(key.clone(), "second"), Err(error) if error.code == "terminal_starting")
        );
        assert!(
            matches!(sessions.reserve(key.clone(), "other"), Err(error) if error.code == "request_id")
        );
        assert_eq!(
            sessions.read(root, "first", &json!({})).unwrap()["output"],
            "existing output"
        );
        drop(pending);
        assert!(sessions.reserve(key, "second").unwrap().is_some());
    }

    #[test]
    fn prompt_setting_honors_missing_and_explicit_workspace_configuration() {
        let temp = tempfile::tempdir().unwrap();
        let checkout = temp.path();
        assert!(!block_on_prompt(checkout, None).unwrap());
        std::fs::write(checkout.join("hub.yml"), "version: 2\n").unwrap();
        let selected = checkout.join("selected.yml");
        std::fs::write(
            &selected,
            "version: 2\nagent_input:\n  block_on_prompt: true\n",
        )
        .unwrap();
        assert!(!block_on_prompt(checkout, None).unwrap());
        assert!(block_on_prompt(checkout, Some(&selected)).unwrap());
        assert!(block_on_prompt(checkout, Some(&checkout.join("missing.yml"))).is_err());
    }

    #[test]
    #[expect(
        clippy::too_many_lines,
        reason = "exercises end-to-end Claude prompt gating and readiness states in one test"
    )]
    fn messages_respect_claude_prompt_setting_and_readiness() {
        let sessions = Sessions::default();
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        std::fs::write(
            root.join("hub.yml"),
            "version: 2\nagent_input:\n  block_on_prompt: true\n",
        )
        .unwrap();
        let (stream, peer) = UnixStream::pair().unwrap();
        let (owner, _owner_peer) = UnixStream::pair().unwrap();
        let terminal = Arc::new(Terminal {
            state: Mutex::default(),
            stream,
            output_scope: crate::features::pagination::scope("agent_terminal_read", &"message")
                .unwrap(),
            workspace: "workspace".into(),
            kind: "claude".into(),
            checkout: root.into(),
            config: None,
            permission_mode: None,
        });
        sessions
            .reserve((root.into(), "agent".into()), "agent")
            .unwrap()
            .unwrap()
            .publish(Session {
                terminal: Arc::clone(&terminal),
                _owner: owner,
            });
        let settle = || terminal.state().changed = Instant::now().checked_sub(QUIET);
        let refusal = |expected: &str| {
            let error = sessions.message(root, "agent", "Continue").unwrap_err();
            assert_eq!(error.code, "agent_busy", "{error:?}");
            assert_eq!(error.context["state"], expected);
            if matches!(expected, "working" | "unknown") {
                assert!(
                    error.message.contains("agent_wait") && error.message.contains("task_note_add"),
                    "{error:?}"
                );
            }
        };
        refusal("unknown");
        terminal.state().append(
            "claude",
            b"\x1b[2K Do you want to proceed?\r\n \xe2\x9d\xaf 1. Yes\r\n Esc to cancel",
        );
        settle();
        refusal("waiting_prompt");
        // The absent setting and explicit false both permit prompt input.
        for config in [
            "version: 2\n",
            "version: 2\nagent_input:\n  block_on_prompt: false\n",
        ] {
            std::fs::write(root.join("hub.yml"), config).unwrap();
            settle();
            assert_eq!(
                sessions.message(root, "agent", "Yes").unwrap()["outcome"],
                "delivered"
            );
            assert_eq!(read_frame(&peer).unwrap().unwrap().0, DATA);
        }
        terminal.state().append(
            "claude",
            b"\x1b[2K\x1b[G\xe2\x94\x82 > \xe2\x94\x82\r\n ? for shortcuts",
        );
        refusal("output_active");
        settle();
        let delivered = sessions
            .message(root, "agent", "Run the tests\nthen report")
            .unwrap();
        assert_eq!(delivered["outcome"], "delivered");
        assert_eq!(delivered["workspace_id"], "workspace");
        assert_eq!(
            read_frame(&peer).unwrap().unwrap(),
            (
                DATA,
                b"\x1b[200~Run the tests\nthen report\x1b[201~\r".to_vec()
            )
        );
        // The delivered turn's own echo must settle before another message.
        refusal("output_active");
        settle();
        assert_eq!(
            sessions.message(root, "agent", "1\r").unwrap_err().code,
            "invalid_arguments"
        );
        let (operator, _operator_peer) = UnixStream::pair().unwrap();
        terminal.state().operator = Some(Arc::new(operator));
        refusal("operator_attached");
        terminal.state().operator = None;
        terminal.state().capture_paused = true;
        refusal("capture_paused");
        // Resumed capture judges only output written after the private gap.
        terminal.state().capture_paused = false;
        let end = {
            let state = terminal.state();
            state.start + state.output.len() as u64
        };
        terminal.state().observed_from = end;
        refusal("unknown");
        // A turn whose progress report says it runs is working while its
        // spinner redraws, without waiting for the screen to settle; a report
        // split across output chunks still counts.
        terminal.state().append("claude", b"\x1b]9;4");
        terminal.state().append("claude", b";3;\x07");
        terminal.state().append(
            "claude",
            b"\x1b[?2026h\x1b[7A\xe2\x9c\xb6\x1b[25G7\x1b[?2026l",
        );
        refusal("working");
        // A report counts only once its terminator arrives; the cleared
        // report then leaves an unrecognized screen unknown, not idle.
        terminal.state().append("claude", b"\x1b]9;4;0");
        refusal("working");
        terminal.state().append("claude", b";\x07");
        settle();
        refusal("unknown");
        std::fs::write(
            root.join("hub.yml"),
            "version: 2\nagent_input:\n  block_on_prompt: invalid\n",
        )
        .unwrap();
        terminal.state().append(
            "claude",
            b"\x1b[2K Do you want to proceed?\r\n Esc to cancel",
        );
        settle();
        assert_eq!(
            sessions
                .message(root, "agent", "Continue")
                .unwrap_err()
                .code,
            "agent_input_config"
        );
        terminal
            .state()
            .append("claude", b"\x1b[2K\x1b[G> \r\n ? for shortcuts");
        settle();
        assert_eq!(
            sessions.message(root, "agent", "Continue").unwrap()["outcome"],
            "delivered"
        );
        assert_eq!(read_frame(&peer).unwrap().unwrap().0, DATA);
        std::fs::write(root.join("hub.yml"), "version: 2\n").unwrap();
        terminal.state().closed = true;
        assert_eq!(
            sessions
                .message(root, "agent", "Continue")
                .unwrap_err()
                .code,
            "agent_stopped"
        );
    }

    #[test]
    fn terminal_capture_drains_while_message_keeps_exclusive_input() {
        let sessions = Sessions::default();
        let root = Path::new("fixture");
        let (stream, peer) = UnixStream::pair().unwrap();
        setsockopt(&stream, SndBuf, &1024).unwrap();
        stream.set_write_timeout(Some(HANDSHAKE_TIMEOUT)).unwrap();
        peer.set_read_timeout(Some(HANDSHAKE_TIMEOUT)).unwrap();
        let (owner, _owner_peer) = UnixStream::pair().unwrap();
        let terminal = Arc::new(Terminal {
            state: Mutex::default(),
            stream,
            output_scope: crate::features::pagination::scope("agent_terminal_read", &"message")
                .unwrap(),
            workspace: "workspace".into(),
            kind: "claude".into(),
            checkout: root.into(),
            config: None,
            permission_mode: None,
        });
        {
            let mut state = terminal.state();
            state.append("claude", b"\x1b[2K ? for shortcuts");
            state.changed = Instant::now().checked_sub(QUIET);
        }
        sessions
            .reserve((root.into(), "agent".into()), "agent")
            .unwrap()
            .unwrap()
            .publish(Session {
                terminal: Arc::clone(&terminal),
                _owner: owner,
            });
        let prompt = "x".repeat(MESSAGE_BYTES);
        thread::scope(|scope| {
            let mut peer = peer;
            scope.spawn(|| capture(&terminal));
            let delivery = scope.spawn(|| sessions.message(root, "agent", &prompt));

            // Read only the header, leaving the paste blocked on the small send buffer.
            let mut header = [0; 5];
            peer.read_exact(&mut header).unwrap();
            assert_eq!(header[0], DATA);
            let error = sessions.message(root, "agent", "Continue").unwrap_err();
            assert_eq!(error.code, "agent_busy", "{error:?}");
            assert_eq!(error.context["state"], "output_active");
            write_frame(&peer, DATA, b"terminal redraw").unwrap();
            let deadline = Instant::now() + HANDSHAKE_TIMEOUT;
            while !terminal.state().output.ends_with(b"terminal redraw") {
                assert!(
                    Instant::now() < deadline,
                    "terminal redraw was not captured"
                );
                thread::sleep(Duration::from_millis(1));
            }
            for mode in [ATTACH, RESUME_CAPTURE] {
                let (operator, waiting) = UnixStream::pair().unwrap();
                waiting.set_read_timeout(Some(HANDSHAKE_TIMEOUT)).unwrap();
                write_frame(&waiting, mode, &[]).unwrap();
                waiting.shutdown(Shutdown::Write).unwrap();
                relay_operator(&terminal, operator, None).unwrap();
                assert_eq!(read_frame(&waiting).unwrap(), None);
            }

            let length = u32::from_be_bytes(header[1..].try_into().unwrap()) as usize;
            let mut paste = vec![0; length];
            peer.read_exact(&mut paste).unwrap();
            assert_eq!(
                paste,
                crate::features::agents::claude::submission(&prompt).unwrap()
            );
            assert_eq!(delivery.join().unwrap().unwrap()["outcome"], "delivered");
        });
    }

    #[test]
    fn observers_are_answered_while_an_operator_holds_the_only_attachment() {
        let temp = tempfile::tempdir_in("/tmp").unwrap();
        let path = temp.path().join("terminal");
        let listener = Listener::bind(path.clone()).unwrap();
        let (stream, _peer) = UnixStream::pair().unwrap();
        let terminal = Terminal {
            state: Mutex::default(),
            stream,
            output_scope: crate::features::pagination::scope("agent_terminal_read", &"observe")
                .unwrap(),
            workspace: "workspace".into(),
            kind: "claude".into(),
            checkout: "fixture".into(),
            config: None,
            permission_mode: Some(Selection::Auto(&["--permission-mode", "auto"])),
        };
        let settle = |bytes: &[u8]| {
            let mut state = terminal.state();
            state.append("claude", bytes);
            state.changed = Instant::now().checked_sub(QUIET);
        };
        settle(b"\x1b[2K\x1b[G> \r\n ? for shortcuts");
        let (wake, closed) = UnixStream::pair().unwrap();
        thread::scope(|scope| {
            scope.spawn(|| serve_operator(&terminal, &listener.socket, &closed, None));
            let observed = observe_at(&path, &json!({}), HANDSHAKE_TIMEOUT).unwrap();
            assert_eq!(observed["screen"], "idle", "{observed}");
            assert_eq!(observed["workspace_id"], "workspace", "{observed}");
            // Only a replayed start asks for the launch's permission mode.
            assert!(observed.get("permission_mode").is_none(), "{observed}");
            let observed =
                observe_at(&path, &json!({"permission_mode":true}), HANDSHAKE_TIMEOUT).unwrap();
            assert_eq!(observed["permission_mode"], "auto", "{observed}");
            let attach = || {
                let operator = connect_operator(&path, "missing").unwrap();
                operator.set_read_timeout(Some(HANDSHAKE_TIMEOUT)).unwrap();
                write_frame(&operator, ATTACH, &[]).unwrap();
                operator
            };
            let operator = attach();
            assert_eq!(read_frame(&operator).unwrap().unwrap().0, ATTACHED);
            // The attachment's replayed screen comes before anything else.
            assert_eq!(read_frame(&operator).unwrap().unwrap().0, DATA);
            let observed = observe_at(&path, &json!({}), HANDSHAKE_TIMEOUT).unwrap();
            assert_eq!(observed["screen"], "unknown", "{observed}");
            assert_eq!(observed["reason"], "operator_attached", "{observed}");
            // A second attachment is refused rather than queued.
            assert_eq!(read_frame(&attach()).unwrap(), None);
            drop(operator);
            let deadline = Instant::now() + HANDSHAKE_TIMEOUT;
            while terminal.state().operator.is_some() {
                assert!(Instant::now() < deadline, "the attachment did not end");
                thread::sleep(Duration::from_millis(1));
            }
            // Only the MCP owner pauses capture after a private attachment.
            terminal.state().capture_paused = false;
            settle(b"\x1b[2K Do you want to proceed?\r\n \xe2\x9d\xaf 1. Yes\r\n Esc to cancel");
            let observed = observe_at(&path, &json!({}), HANDSHAKE_TIMEOUT).unwrap();
            assert_eq!(observed["screen"], "attention", "{observed}");
            assert!(
                observed["excerpt"]
                    .as_str()
                    .unwrap()
                    .ends_with("Do you want to proceed?\n ❯ 1. Yes\n Esc to cancel"),
                "{observed}"
            );
            // The cursor reads from the start of that screen.
            let cursor = observed["terminal_cursor"].as_str().unwrap();
            let Position::Keyset(bytes) = terminal.output_scope.decode(cursor).unwrap() else {
                panic!("terminal cursors are keysets");
            };
            let offset = u64::from_be_bytes(bytes.try_into().unwrap());
            let (page, _) = terminal.state().page(Some(offset), 8192).unwrap();
            assert!(
                page["output"]
                    .as_str()
                    .unwrap()
                    .starts_with(" Do you want to proceed?"),
                "{page}"
            );
            terminal.state().append("claude", b"working");
            let observed = observe_at(&path, &json!({}), HANDSHAKE_TIMEOUT).unwrap();
            assert_eq!(
                (&observed["screen"], &observed["reason"]),
                (&json!("working"), &json!("output_active"))
            );
            drop(wake);
        });
    }

    #[test]
    fn a_redrawing_running_turn_reads_as_working_and_other_changes_wait() {
        let (stream, _peer) = UnixStream::pair().unwrap();
        let terminal = Terminal {
            state: Mutex::default(),
            stream,
            output_scope: crate::features::pagination::scope("agent_terminal_read", &"redraw")
                .unwrap(),
            workspace: "workspace".into(),
            kind: "claude".into(),
            checkout: "fixture".into(),
            config: None,
            permission_mode: None,
        };
        let mut state = terminal.state();
        // The spinner never leaves the screen quiet for a second.
        state.append("claude", b"\x1b[2K working (esc to interrupt)");
        state.changed = Some(Instant::now());
        assert_eq!(
            terminal.read_screen(&state, Instant::now()),
            Some(Screen::Working)
        );
        state.append(
            "claude",
            b"\x1b[2K Do you want to proceed?\r\n Esc to cancel",
        );
        state.changed = Some(Instant::now());
        assert_eq!(terminal.read_screen(&state, Instant::now()), None);
        // A turn known only from its progress report reads as running while
        // its spinner redraws, distinct from a screen that shows the turn.
        state.append(
            "claude",
            b"\x1b]9;4;3;\x07\x1b[?2026h\xe2\x9c\xb6 7\x1b[?2026l",
        );
        assert_eq!(
            terminal.read_screen(&state, Instant::now()),
            Some(Screen::Running)
        );
    }

    #[test]
    fn codex_osc_7501_reports_drive_screen_state_and_honor_bounded_grace_window() {
        let (stream, _peer) = UnixStream::pair().unwrap();
        let terminal = Terminal {
            state: Mutex::new(State {
                codex_grace_until: Some(Instant::now() + QUIET),
                ..State::default()
            }),
            stream,
            output_scope: crate::features::pagination::scope("agent_terminal_read", &"codex-osc")
                .unwrap(),
            workspace: "workspace".into(),
            kind: "codex".into(),
            checkout: "fixture".into(),
            config: None,
            permission_mode: None,
        };
        let mut state = terminal.state();
        // Slow startup before any output waits during the bounded grace window.
        assert_eq!(terminal.read_screen(&state, Instant::now()), None);
        // Sustained non-OSC redraws do not extend codex_grace_until.
        let grace = state.codex_grace_until;
        state.append("codex", b"loading");
        assert_eq!(state.codex_grace_until, grace);
        assert_eq!(terminal.read_screen(&state, Instant::now()), None);
        // Once the grace deadline passes, sustained redraws settle to not_observable.
        let expired = Instant::now().checked_sub(Duration::from_millis(1));
        state.codex_grace_until = expired;
        state.append("codex", b"\rredrawing");
        assert_eq!(state.codex_grace_until, expired);
        assert_eq!(
            terminal.read_screen(&state, Instant::now()),
            Some(Screen::Unknown(NOT_OBSERVABLE))
        );
        // A split OSC 7501 report updates immediately once its terminator arrives.
        state.append("codex", b"\x1b]7501;state=work");
        state.append("codex", b"ing:app=codex\x1b\\");
        assert_eq!(state.codex_grace_until, None);
        assert_eq!(
            terminal.read_screen(&state, Instant::now()),
            Some(Screen::Working)
        );
        state.append(
            "codex",
            b"\x1b[7;1H  1. Review hooks\x1b[8;3H2.\x1b[8;6HTrust\x1b]7501;state=blocked:app=codex:kind=permission:id=startup/hooks\x1b\\",
        );
        assert_eq!(
            terminal.read_screen(&state, Instant::now()),
            Some(Screen::Attention {
                kind: "approval",
                id: Some("startup/hooks".into()),
                excerpt: "  1. Review hooks\n2. Trust".into(),
            })
        );
        state.append("codex", b"\x1b]7501;state=idle:app=codex\x1b\\");
        assert_eq!(
            terminal.read_screen(&state, Instant::now()),
            Some(Screen::Idle { interrupted: false })
        );
        state.append("codex", b"\x1b]7501;state=done:app=codex\x07");
        assert_eq!(
            terminal.read_screen(&state, Instant::now()),
            Some(Screen::Idle { interrupted: false })
        );
        state.append("codex", b"\x1b]7501;state=clear\x1b\\");
        assert_eq!(
            terminal.read_screen(&state, Instant::now()),
            Some(Screen::Unknown(NOT_OBSERVABLE))
        );
        state.append("codex", b"\x1b]7501;state=working:app=codex\x1b\\");
        state.capture_paused = true;
        assert_eq!(
            terminal.read_screen(&state, Instant::now()),
            Some(Screen::Unknown("capture_paused"))
        );
    }

    #[test]
    fn codex_attachment_handshake_advances_observation_watermark_for_cli_and_mcp() {
        for replay_digest in [Some("cli-digest"), None] {
            let (stream, _peer) = UnixStream::pair().unwrap();
            let terminal = Terminal {
                state: Mutex::default(),
                stream,
                output_scope: crate::features::pagination::scope(
                    "agent_terminal_read",
                    &"codex-attach",
                )
                .unwrap(),
                workspace: "workspace".into(),
                kind: "codex".into(),
                checkout: "fixture".into(),
                config: None,
                permission_mode: None,
            };
            terminal.state().append(
                "codex",
                b"Secret prompt\x1b]7501;state=blocked:app=codex:kind=permission:id=pre\x1b\\",
            );
            assert!(matches!(
                terminal.read_screen(&terminal.state(), Instant::now()),
                Some(Screen::Attention { .. })
            ));

            let (client, server) = UnixStream::pair().unwrap();
            write_frame(&client, ATTACH, &[]).unwrap();
            let operator = handshake(&terminal, server, replay_digest)
                .unwrap()
                .expect("attachment accepted");
            assert_eq!(read_frame(&client).unwrap(), Some((ATTACHED, Vec::new())));
            // Replay still delivers retained output to the attaching user.
            let (kind, replayed) = read_frame(&client).unwrap().unwrap();
            assert_eq!(kind, DATA);
            assert!(replayed.starts_with(b"Secret prompt"));
            assert_eq!(
                terminal.read_screen(&terminal.state(), Instant::now()),
                Some(Screen::Unknown("operator_attached"))
            );
            end_attachment(&terminal, &operator);

            if replay_digest.is_none() {
                assert_eq!(
                    terminal.read_screen(&terminal.state(), Instant::now()),
                    Some(Screen::Unknown("capture_paused"))
                );
                let (client, server) = UnixStream::pair().unwrap();
                write_frame(&client, RESUME_CAPTURE, &[]).unwrap();
                assert!(handshake(&terminal, server, None).unwrap().is_none());
                assert_eq!(read_frame(&client).unwrap(), Some((ATTACHED, Vec::new())));
            }

            // Ordinary post-detach output must not resurrect the pre-attachment blocked report.
            {
                let mut state = terminal.state();
                state.codex_grace_until = Instant::now().checked_sub(Duration::from_millis(1));
                state.append("codex", b"ordinary redraw after detach");
                assert_eq!(
                    terminal.read_screen(&state, Instant::now()),
                    Some(Screen::Unknown(NOT_OBSERVABLE))
                );
                // A fresh post-detach blocked report must not leak pre-attachment screen text.
                state.append(
                    "codex",
                    b"\nNew choice\x1b]7501;state=blocked:app=codex:kind=question\x1b\\",
                );
                assert_eq!(
                    terminal.read_screen(&state, Instant::now()),
                    Some(Screen::Attention {
                        kind: "question",
                        id: None,
                        excerpt: "ordinary redraw after detach\nNew choice".into(),
                    })
                );
            }
        }
    }

    #[test]
    fn a_new_codex_prompt_id_replaces_the_previous_request_without_a_turn() {
        let mut state = State::default();
        let mut watch = ScreenWatch::default();
        state.append(
            "codex",
            b"First?\x1b]7501;state=blocked:kind=permission:id=one\x07",
        );
        state.append(
            "codex",
            b"\x1b]7501;state=blocked:kind=permission:id=one\x07",
        );
        state.append(
            "codex",
            b"Second?\x1b]7501;state=blocked:kind=permission:id=two\x07",
        );
        let events: Vec<_> = state
            .codex_pending
            .drain(..)
            .flat_map(|screen| watch.update(screen))
            .collect();
        assert_eq!(
            events.iter().map(|event| event.kind).collect::<Vec<_>>(),
            [
                "agent.needs_input",
                "agent.input_resolved",
                "agent.needs_input"
            ]
        );
        assert_eq!(events[2].fields["excerpt"], "Second?");
    }

    #[test]
    fn codex_fast_transitions_queue_in_order_for_screen_watch() {
        let mut state = State::default();
        let mut watch = ScreenWatch::default();

        // A fast working -> done turn in a single chunk must still emit agent.turn_settled.
        state.append(
            "codex",
            b"\x1b]7501;state=working:app=codex\x1b\\\x1b]7501;state=done:app=codex\x1b\\",
        );
        let events: Vec<_> = state
            .codex_pending
            .drain(..)
            .flat_map(|screen| watch.update(screen))
            .collect();
        assert_eq!(events.len(), 1, "{events:?}");
        assert_eq!(events[0].kind, "agent.turn_settled");

        // Back-to-back blocked -> working -> blocked in one chunk emits both prompts cleanly.
        state.append(
            "codex",
            b"First prompt\x1b]7501;state=blocked:app=codex:kind=permission\x1b\\\
              \x1b]7501;state=working:app=codex\x1b\\\
              \nSecond prompt\x1b]7501;state=blocked:app=codex:kind=question\x1b\\",
        );
        let events: Vec<_> = state
            .codex_pending
            .drain(..)
            .flat_map(|screen| watch.update(screen))
            .collect();
        let kinds: Vec<_> = events.iter().map(|event| event.kind).collect();
        assert_eq!(
            kinds,
            vec![
                "agent.needs_input",
                "agent.input_resolved",
                "agent.needs_input"
            ]
        );
        assert_eq!(events[0].fields["kind"], "approval");
        assert!(
            events[0].fields["excerpt"]
                .as_str()
                .unwrap()
                .contains("Approval prompt unknown")
        );
        assert_eq!(events[2].fields["kind"], "question");
        // Text from the resolved approval must not appear in the new question.
        assert_eq!(events[2].fields["excerpt"], "Second prompt");
    }

    #[test]
    fn idle_operator_listener_wakes_on_capture_close() {
        let temp = tempfile::tempdir_in("/tmp").unwrap();
        let listener = Listener::bind(temp.path().join("terminal")).unwrap();
        let (stream, _peer) = UnixStream::pair().unwrap();
        let terminal = Terminal {
            state: Mutex::default(),
            stream,
            output_scope: crate::features::pagination::scope("agent_terminal_read", &"idle")
                .unwrap(),
            workspace: String::new(),
            kind: "claude".into(),
            checkout: "fixture".into(),
            config: None,
            permission_mode: None,
        };
        let (wake, closed) = UnixStream::pair().unwrap();
        let (done, wait) = std::sync::mpsc::channel();
        let worker = thread::spawn(move || {
            serve_operator(&terminal, &listener.socket, &closed, None);
            done.send(()).unwrap();
        });
        drop(wake);
        wait.recv_timeout(HANDSHAKE_TIMEOUT).unwrap();
        worker.join().unwrap();
    }

    #[test]
    fn terminal_pages_wait_for_split_utf8_without_consuming_bytes() {
        for character in ["¢", "€", "💡"] {
            let mut state = State::default();
            state.append("claude", b"a\xff");
            for (index, byte) in character.bytes().enumerate() {
                state.append("claude", &[byte]);
                if index + 1 < character.len() {
                    let (page, position) = state.page(None, 8192).unwrap();
                    assert_eq!(page["output"], "a�", "{page}");
                    assert_eq!(position, Some(2), "{page}");
                }
            }
            let (page, position) = state.page(Some(2), 8192).unwrap();
            assert_eq!(page["output"], character, "{page}");
            assert_eq!(position, Some(2 + character.len() as u64), "{page}");
        }
    }

    #[test]
    fn terminal_pages_consume_an_incomplete_sequence_on_close() {
        let mut state = State::default();
        state.append("claude", b"\xe2\x82");
        assert_eq!(state.page(None, 8192).unwrap().1, Some(0));
        state.closed = true;
        let (page, position) = state.page(None, 8192).unwrap();
        assert_eq!(page["output"], "�", "{page}");
        assert_eq!(position, None, "{page}");
    }

    #[test]
    fn terminal_pages_advance_over_binary_continuation_bytes() {
        let mut state = State::default();
        state.append("claude", &vec![0x80; 9000]);
        let (_, position) = state.page(None, 8192).unwrap();
        assert!(position.is_some_and(|offset| (8189..=8192).contains(&offset)));
        let (_, position) = state.page(position, 4).unwrap();
        assert!(position.is_some_and(|offset| offset >= 8190));
    }

    #[test]
    fn claude_working_transition_overwritten_by_spinner_ticks_resolves_pending_prompt() {
        let (stream, _peer) = UnixStream::pair().unwrap();
        let terminal = Terminal {
            state: Mutex::new(State {
                journal: Journal::new(
                    "fedcba9876543210fedcba9876543210".into(),
                    "0123456789abcdef0123456789abcdef",
                    "workspace",
                    "claude",
                ),
                ..State::default()
            }),
            stream,
            output_scope: crate::features::pagination::scope("agent_terminal_read", &"resolve")
                .unwrap(),
            workspace: "workspace".into(),
            kind: "claude".into(),
            checkout: "fixture".into(),
            config: None,
            permission_mode: None,
        };
        let mut watch = ScreenWatch::default();
        let elicitation = concat!(
            "\x1b[?2026h",
            "MCP server \u{201c}hub\u{201d} requests your input\r\n",
            "Claude Code approval \u{b7} execution 0123456789abcdef0123456789abcdef\r\n",
            "Allow \"Bash\" once?\r\n",
            "  Accept    \u{276f} Decline\r\n",
            "\u{2191}/\u{2193} to navigate \u{b7} esc to answer later\x1b[?2026l",
        );
        {
            let mut state = terminal.state();
            state.append("claude", elicitation.as_bytes());
            state.changed = Instant::now().checked_sub(QUIET);
            for screen in collect_screens(&terminal, &mut state, Instant::now()) {
                for event in watch.update(screen) {
                    state.journal.push(event);
                }
            }
            assert_eq!(
                state.journal.pending().unwrap()["kind"],
                "approval",
                "MCP elicitation should enter pending needs_input"
            );
            // User answers the prompt: Claude draws "esc to interrupt" and
            // immediately overwrites it with spinner ticks before the next poll.
            state.append(
                "claude",
                b"\x1b]9;4;3;\x07\x1b[?2026hworking (esc to interrupt)\x1b[?2026l",
            );
            state.append("claude", b"\x1b[?2026h\xe2\x9c\xb6 7\x1b[?2026l");
            for screen in collect_screens(&terminal, &mut state, Instant::now()) {
                for event in watch.update(screen) {
                    state.journal.push(event);
                }
            }
            assert!(
                state.journal.pending().is_none(),
                "working transition must resolve pending needs_input even after spinner redraws"
            );
            // Repeat with an unrecognized final frame after Working: the
            // observed Working must still resolve pending needs_input before
            // recording the Unknown screen.
            state.append("claude", elicitation.as_bytes());
            state.changed = Instant::now().checked_sub(QUIET);
            for screen in collect_screens(&terminal, &mut state, Instant::now()) {
                for event in watch.update(screen) {
                    state.journal.push(event);
                }
            }
            assert!(state.journal.pending().is_some());
            state.append(
                "claude",
                b"\x1b]9;4;3;\x07\x1b[?2026hworking (esc to interrupt)\x1b[?2026l",
            );
            state.append(
                "claude",
                b"\x1b]9;4;0;\x07\x1b[?2026h\xe2\x9c\xbb Baked for 1m 12s\x1b[?2026l",
            );
            state.changed = Instant::now().checked_sub(QUIET);
            let mut saw_unknown = false;
            for screen in collect_screens(&terminal, &mut state, Instant::now()) {
                if matches!(screen, Screen::Unknown(_)) {
                    saw_unknown = true;
                }
                for event in watch.update(screen) {
                    state.journal.push(event);
                }
            }
            assert!(saw_unknown, "unknown screen diagnostic must be preserved");
            assert!(
                state.journal.pending().is_none(),
                "working transition must resolve pending needs_input even before an unrecognized frame"
            );
        }
    }

    #[test]
    fn relay_observation_endpoint_reports_permission_mode_and_refuses_watch_and_attach() {
        let temp = tempfile::tempdir_in("/tmp").unwrap();
        let path = temp.path().join("relay.sock");
        let listener = Listener::bind(path.clone()).unwrap();
        let _owner = permission_observation::serve(
            listener,
            &Selection::Auto(&["--permission-mode", "auto"]),
        )
        .unwrap();
        let mut report = json!({"source": "terminal"});
        permission_observation::read(&path, HANDSHAKE_TIMEOUT, &mut report);
        assert_eq!(report["permission_mode"], "auto", "{report}");
        let watch_err = observe_at(&path, &json!({"since": null}), HANDSHAKE_TIMEOUT).unwrap_err();
        assert_eq!(watch_err.code, "agent_capability", "{watch_err:?}");
        assert!(watch_err.message.contains("agent_run"), "{watch_err:?}");
        let attach_err = connect_attachment(&path, ATTACH).unwrap_err();
        assert_eq!(attach_err.code, "terminal_attach", "{attach_err:?}");
        assert!(attach_err.message.contains("agent_run"), "{attach_err:?}");
    }

    #[test]
    fn connect_operator_distinguishes_permission_denied_from_missing_terminal() {
        let temp = tempfile::tempdir_in("/tmp").unwrap();
        let missing = connect_operator(&temp.path().join("absent.sock"), "missing").unwrap_err();
        assert_eq!(missing.code, "terminal_missing", "{missing:?}");
        let locked = temp.path().join("locked");
        std::fs::create_dir(&locked).unwrap();
        let socket = locked.join("exec.sock");
        let _listener = Listener::bind(socket.clone()).unwrap();
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).unwrap();
        let result = connect_operator(&socket, "missing");
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o700)).unwrap();
        let error = result.unwrap_err();
        assert_eq!(error.code, "io_error", "{error:?}");
        assert!(!error.manager_access_denied, "{error:?}");
        assert!(error.message.contains("agent_wait"), "{error:?}");
    }

    #[test]
    fn refresh_screen_waits_for_resize_redraw_and_restores_size() {
        let (stream, peer) = UnixStream::pair().unwrap();
        peer.set_read_timeout(Some(HANDSHAKE_TIMEOUT)).unwrap();
        let terminal = Arc::new(Terminal {
            state: Mutex::new(State {
                attached_size: Some(resize(40, 120)),
                ..State::default()
            }),
            stream,
            output_scope: crate::features::pagination::scope("agent_terminal_read", &"refresh")
                .unwrap(),
            workspace: "workspace".into(),
            kind: "claude".into(),
            checkout: "fixture".into(),
            config: None,
            permission_mode: None,
        });
        let peer_terminal = Arc::clone(&terminal);
        thread::scope(|scope| {
            let reader = scope.spawn(move || {
                let first = read_frame(&peer).unwrap().unwrap();
                // Simulate Claude redrawing in response to the first SIGWINCH.
                peer_terminal
                    .state()
                    .append("claude", b"\x1b[2K ? for shortcuts");
                let second = read_frame(&peer).unwrap().unwrap();
                (first, second)
            });
            let size = terminal.state().attached_size;
            refresh_screen(&terminal, size).unwrap();
            let (first, second) = reader.join().unwrap();
            assert_eq!(first, (RESIZE, resize(39, 120).to_vec()));
            assert_eq!(second, (RESIZE, resize(40, 120).to_vec()));
        });
    }
}
