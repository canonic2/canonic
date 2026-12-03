//! Live agent terminals and local operator attachment.

pub(crate) mod detached;

use super::{
    Error, RawMode, Result, admit_shell, check_terminal_cancellation, focus, model, owned, relay,
    window,
};
use crate::{
    execution::process::terminal::{DATA, RESIZE, read_frame, resize, write_frame},
    features::agents::api::{TERMINAL_PAGE_LIMITS, TERMINAL_PAGE_MIN},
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
    collections::BTreeMap,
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
const MAX_SESSIONS: usize = 16;
const WRITE_TIMEOUT: Duration = Duration::from_millis(500);
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(2);
const ATTACHED: u8 = 16;
const ATTACH: u8 = 17;
const RESUME_CAPTURE: u8 = 18;
const REPLAY: u8 = 19;
const DETACH_KEY: u8 = 0x1d; // Ctrl+]
/// Output this recent means the screen may still be changing.
const QUIET: Duration = Duration::from_secs(1);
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
    pub shield_mode: Option<String>,
    pub shield_token: Option<String>,
}

struct Launch<'a> {
    input: &'a Start,
    root: &'a Path,
    workspace: &'a str,
    kind: &'a str,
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
        if self.terminal.one_turn
            && let Some(digest) = replay_digest
        {
            // A short Claude turn can finish before the CLI user attaches.
            // Keep just its bounded transcript available after exit.
            drop(self.launch_files);
            detached::serve_completed(
                &self.terminal,
                &self.listener.socket,
                digest,
                detached::COMPLETED_TURN_WAIT,
            );
        }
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
        let digest = crate::interface::hash::digest(&serde_json::to_vec(&(
            &input.workspace,
            &input.kind,
            &input.config,
            &invocation.argv,
            invocation.pending_prompt,
            &input.shield_mode,
        ))?);
        Ok(Self {
            input,
            root,
            workspace: &input.workspace,
            kind: &input.kind,
            config: input.config.as_deref(),
            argv: invocation.argv,
            pending_prompt: invocation.pending_prompt,
            id,
            path,
            digest,
        })
    }

    fn result(&self) -> Value {
        let mut result = json!({
            "outcome": "terminal_started",
            "kind": self.kind,
            "workspace_id": self.workspace,
            "execution": self.id,
            "attach_command": project::command(self.root, &format!("agent attach {}", self.id)),
        });
        if let Some(prompt) = self.pending_prompt {
            result["pending_prompt"] = json!(prompt);
        }
        result
    }

    fn prepare(&self, state: &model::Registry) -> Result<TerminalSetup> {
        use crate::features::agents::{capabilities, claude, require_published};
        let registered = state.workspaces.get(self.workspace).ok_or_else(|| {
            Error::new(
                "workspace_missing",
                "the selected workspace is no longer registered",
            )
        })?;
        let checkout = &registered.checkout.path;
        require_published(self.root, checkout, self.kind)?;
        let program = installed_program(&self.argv[0])?;
        if self.kind == "claude"
            && let Some(setup) = claude::profile::prepare(
                self.root,
                state,
                registered,
                &program,
                self.argv.iter().any(|arg| arg == "--"),
            )?
        {
            return Ok(setup);
        }
        let codex_hook_review =
            self.kind == "codex" && matches!(registered.provider.as_str(), "gate" | "git");
        Ok(TerminalSetup {
            program,
            one_turn: false,
            arguments: if codex_hook_review {
                Vec::new()
            } else {
                capabilities::checkout_arguments(self.kind, self.root, checkout)
            },
            codex_hook_review,
            launch_files: None,
        })
    }

    fn open(&self, cancelled: impl Fn() -> bool + Sync) -> Result<(Session, Operator)> {
        let cancelled = Some(&cancelled as &(dyn Fn() -> bool + Sync));
        check_terminal_cancellation(cancelled)?;
        // Reserve the ID before preparing launch configuration.
        let endpoint = manager::admission::endpoint_root(self.root)?;
        storage::directory(&endpoint.path().join("a"))?;
        let listener = Listener::bind(self.path.clone())?;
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
        let TerminalSetup {
            program,
            arguments,
            codex_hook_review,
            launch_files,
            one_turn,
        } = self.prepare(&state)?;
        let mut argv = self.argv.clone();
        argv[0] = program;
        argv.splice(1..1, arguments);
        let environment = self.shield_environment(&state)?;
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
            codex_hook_review,
            cancelled,
            &environment,
        )?;
        check_terminal_cancellation(cancelled)?;
        stream.set_write_timeout(Some(WRITE_TIMEOUT))?;
        let terminal = Arc::new(Terminal {
            state: Mutex::default(),
            stream,
            output_scope,
            workspace: self.workspace.to_owned(),
            kind: self.kind.to_owned(),
            one_turn,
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

    fn shield_environment(&self, state: &model::Registry) -> Result<Vec<(String, String)>> {
        use crate::features::agents::shield;
        if let Some(token) = &self.input.shield_token {
            return Ok(vec![(shield::TOKEN_ENV.into(), token.clone())]);
        }
        if self.input.shield_mode.is_none() {
            return Ok(Vec::new());
        }
        let checkout = &state.workspaces[self.workspace].checkout.path;
        shield::mcp_environment(
            checkout,
            project::root_of(self.root),
            &json!({
                "kind": self.kind,
                "workspace": self.workspace,
                "model": self.input.model,
                "shield_mode": self.input.shield_mode,
            }),
        )
    }
}

pub(crate) struct TerminalSetup {
    pub(crate) one_turn: bool,
    pub(crate) program: String,
    pub(crate) arguments: Vec<String>,
    pub(crate) codex_hook_review: bool,
    pub(crate) launch_files: Option<tempfile::TempDir>,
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
    one_turn: bool,
}

#[derive(Default)]
struct State {
    /// Bytes shown to the user during attachment never enter this buffer.
    output: Vec<u8>,
    start: u64,
    closed: bool,
    operator: Option<Arc<UnixStream>>,
    capture_paused: bool,
    delivering: bool,
    /// When output, or a delivered message, last reached the terminal.
    changed: Option<Instant>,
    /// The first retained byte written after the last private attachment;
    /// earlier bytes no longer show the current screen.
    observed_from: u64,
}

impl State {
    fn append(&mut self, bytes: &[u8]) {
        self.changed = Some(Instant::now());
        self.output.extend_from_slice(bytes);
        let discard = self.output.len().saturating_sub(RETAINED_BYTES);
        self.output.drain(..discard);
        self.start += discard as u64;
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
        if sessions.len() >= MAX_SESSIONS {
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
        if sessions.len() >= MAX_SESSIONS {
            return Err(Error::new(
                "terminal_capacity",
                "close a terminal before starting another",
            ));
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
        if let Some(reservation) = self.reserve(key, &launch.digest)? {
            let (session, operator) = launch.open(cancelled)?;
            thread::Builder::new().spawn(move || operator.serve(None))?;
            reservation.publish(session);
        }
        Ok(launch.result())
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
                "this MCP connection does not own that terminal",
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
        if terminal.one_turn {
            return Err(Error::new(
                "agent_capability",
                "non-interactive Claude starts accept one turn",
            ));
        }
        if terminal.kind != "claude" {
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
            return Err(error);
        }
        if prompt.len() > MESSAGE_BYTES {
            return Err(Error::new(
                "invalid_arguments",
                format!("a terminal message holds at most {MESSAGE_BYTES} bytes"),
            ));
        }
        let Some(bytes) = crate::features::agents::claude::submission(prompt) else {
            return Err(Error::new(
                "invalid_arguments",
                "a terminal message needs text and may contain no control characters other than newlines and tabs",
            ));
        };
        {
            let mut state = terminal.state();
            busy(&state, Instant::now())?;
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
        let terminal = self.terminal(root, id)?;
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
        let cursor = position
            .map(|offset| {
                terminal
                    .output_scope
                    .encode(&Position::Keyset(offset.to_be_bytes().to_vec()))
            })
            .transpose()?;
        page["next_cursor"] = json!(cursor);
        if page["closed"] == true
            && let Ok(result) = owned::execution(root, id)
            && super::terminal_phase(&result["execution"])
        {
            page["exit_status"] = json!(super::exit_status(&result));
        }
        Ok(page)
    }
}

/// Refuses unless the terminal's observed output shows it idle and settled.
fn busy(state: &State, now: Instant) -> Result<()> {
    let (state_name, message) = if state.closed {
        return Err(Error::new("agent_stopped", "the agent terminal has ended"));
    } else if state.operator.is_some() {
        (
            "operator_attached",
            "a local user is attached with exclusive input",
        )
    } else if state.capture_paused {
        (
            "capture_paused",
            "output after a private attachment is not observed; resume capture first",
        )
    } else if state.delivering {
        ("output_active", "a message is still being delivered")
    } else if state
        .changed
        .is_some_and(|changed| now.duration_since(changed) < QUIET)
    {
        ("output_active", "the terminal screen is still changing")
    } else {
        let observed = usize::try_from(state.observed_from.saturating_sub(state.start))
            .unwrap_or(usize::MAX)
            .min(state.output.len());
        match crate::features::agents::claude::input_ready(&state.output[observed..]) {
            Ok(()) => return Ok(()),
            Err(busy) => (busy.state(), busy.message()),
        }
    };
    let mut error = Error::new(
        "agent_busy",
        format!("{message}; nothing was sent. Read it with agent_terminal_read and retry later"),
    );
    error.context.insert("state".into(), json!(state_name));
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
            state.append(&bytes);
        }
    }
    let mut state = terminal.state();
    state.closed = true;
    if let Some(operator) = &state.operator {
        let _ = operator.shutdown(Shutdown::Both);
    }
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
                if canonic_process_kit::endpoint::check_peer(&stream).is_ok() {
                    let _ = relay_operator(terminal, stream, replay_digest);
                }
            }
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {}
            Err(_) => break,
        }
    }
}

fn connect_operator(path: &Path, missing: &str) -> Result<UnixStream> {
    let stream = UnixStream::connect(path).map_err(|_| Error::new("terminal_missing", missing))?;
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
    // Accepted sockets can inherit the listener's nonblocking mode on macOS.
    stream.set_nonblocking(false)?;
    stream.set_write_timeout(Some(WRITE_TIMEOUT))?;
    stream.set_read_timeout(Some(HANDSHAKE_TIMEOUT))?;
    let Some((mode, payload)) = read_frame(&stream)? else {
        return Ok(());
    };
    if mode == REPLAY {
        let same = replay_digest.is_some_and(|digest| digest.as_bytes() == payload);
        return write_frame(&stream, REPLAY, if same { b"same" } else { b"different" })
            .map_err(Into::into);
    }
    if !payload.is_empty() || !matches!(mode, ATTACH | RESUME_CAPTURE) {
        return Ok(());
    }
    stream.set_read_timeout(None)?;
    let stream = Arc::new(stream);
    {
        let mut state = terminal.state();
        if state.closed && terminal.one_turn && replay_digest.is_some() && mode == ATTACH {
            return detached::send_transcript(stream.as_ref(), &state.output);
        }
        if state.closed || state.delivering {
            return Ok(());
        }
        write_frame(stream.as_ref(), ATTACHED, &[])?;
        if mode == RESUME_CAPTURE {
            state.capture_paused = false;
            state.observed_from = state.start + state.output.len() as u64;
            return Ok(());
        }
        // Only the MCP connection keeps capture paused after a private attachment.
        state.capture_paused = replay_digest.is_none();
        // An incomplete public suffix cannot continue across a private gap.
        let available = state.available_bytes();
        state.output.truncate(available);
        if !state.output.is_empty() {
            write_frame(stream.as_ref(), DATA, &state.output)?;
        }
        state.operator = Some(Arc::clone(&stream));
    }
    while let Ok(Some((kind, bytes))) = read_frame(stream.as_ref()) {
        if !matches!(kind, DATA | RESIZE) || terminal.send(kind, &bytes).is_err() {
            break;
        }
    }
    let _ = stream.shutdown(Shutdown::Both);
    terminal.state().operator = None;
    Ok(())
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
    if !(io::stdin().is_terminal() && io::stdout().is_terminal()) {
        return Err(Error::new(
            "terminal_required",
            "run hub agent attach in an interactive terminal",
        ));
    }
    let stream = connect_operator(&socket_path(root, id)?, "the agent terminal is unavailable")?;
    let attach_error = |step, error| Error::new("terminal_attach", format!("{step}: {error}"));
    stream
        .set_read_timeout(Some(HANDSHAKE_TIMEOUT))
        .map_err(|error| attach_error("set attachment deadline", error))?;
    let mode = if resume_capture {
        RESUME_CAPTURE
    } else {
        ATTACH
    };
    write_frame(&stream, mode, &[]).map_err(|error| attach_error("request attachment", error))?;
    let Ok(Some((ATTACHED, payload))) = read_frame(&stream) else {
        return Err(Error::new(
            "terminal_attach",
            "the terminal closed or its input is busy; retry when idle",
        ));
    };
    if let Some(status) = detached::read_transcript(root, id, &stream, &payload)? {
        return Ok(status);
    }
    if resume_capture {
        return Ok(0);
    }
    stream
        .set_read_timeout(None)
        .map_err(|error| attach_error("clear attachment deadline", error))?;
    let raw = RawMode::enter();
    let (focus, pending, late) = focus::Mode::capture(raw.0.is_some())
        .map_err(|error| attach_error("capture terminal focus mode", error))?;
    let signals = relay::Signals::register()?;
    let size = window();
    write_frame(&stream, RESIZE, &resize(size.rows, size.cols))
        .map_err(|error| attach_error("send terminal size", error))?;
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
    Ok(status.unwrap_or(0))
}

#[cfg(test)]
mod tests {
    use super::*;
    use nix::sys::socket::{setsockopt, sockopt::SndBuf};
    use std::io::Read;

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
            one_turn: false,
        });
        terminal.state().append(b"existing output");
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
    fn messages_reach_only_an_idle_settled_claude_terminal() {
        let sessions = Sessions::default();
        let root = Path::new("fixture");
        let (stream, peer) = UnixStream::pair().unwrap();
        let (owner, _owner_peer) = UnixStream::pair().unwrap();
        let terminal = Arc::new(Terminal {
            state: Mutex::default(),
            stream,
            output_scope: crate::features::pagination::scope("agent_terminal_read", &"message")
                .unwrap(),
            workspace: "workspace".into(),
            kind: "claude".into(),
            one_turn: false,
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
        };
        refusal("unknown");
        terminal
            .state()
            .append(b"\x1b[2K Do you want to proceed?\r\n \xe2\x9d\xaf 1. Yes\r\n Esc to cancel");
        settle();
        refusal("waiting_prompt");
        terminal
            .state()
            .append(b"\x1b[2K\x1b[G\xe2\x94\x82 > \xe2\x94\x82\r\n ? for shortcuts");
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
            one_turn: false,
        });
        {
            let mut state = terminal.state();
            state.append(b"\x1b[2K ? for shortcuts");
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
            one_turn: false,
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
            state.append(b"a\xff");
            for (index, byte) in character.bytes().enumerate() {
                state.append(&[byte]);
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
        state.append(b"\xe2\x82");
        assert_eq!(state.page(None, 8192).unwrap().1, Some(0));
        state.closed = true;
        let (page, position) = state.page(None, 8192).unwrap();
        assert_eq!(page["output"], "�", "{page}");
        assert_eq!(position, None, "{page}");
    }

    #[test]
    fn terminal_pages_advance_over_binary_continuation_bytes() {
        let mut state = State::default();
        state.append(&vec![0x80; 9000]);
        let (_, position) = state.page(None, 8192).unwrap();
        assert!(position.is_some_and(|offset| (8189..=8192).contains(&offset)));
        let (_, position) = state.page(position, 4).unwrap();
        assert!(position.is_some_and(|offset| offset >= 8190));
    }
}
