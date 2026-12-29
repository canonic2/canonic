//! Command-line targets: `command`, `terminal` and `mcp` programs driven
//! through the same `connect` / `act` / `observe` / `wait` / `status` /
//! `disconnect` loop as devices and browsers.
//!
//! Each connected program runs in its own isolated run (see
//! [`crate::isolation`]) seeded from an optional cached fixture (see
//! [`crate::fixture`]). The per-user manager owns live sessions, so the CLI
//! and every MCP connection share them; goal files and suites start
//! sessions in-process through the same [`Session`] type.

pub(crate) mod binary;
pub(crate) mod capture;
pub(crate) mod command;
pub(crate) mod config;
pub(crate) mod keys;
pub(crate) mod mcp;
pub(crate) mod record;
pub(crate) mod schema;
pub(crate) mod terminal;
pub(crate) mod transcript;

use crate::error::{Error, Result};
use crate::isolation::{Findings, RunRoot, Violation};
use config::CliProject;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use transcript::Transcript;

/// The kinds of program target.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Kind {
    Command,
    Terminal,
    Mcp,
}

impl Kind {
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Command => "command",
            Self::Terminal => "terminal",
            Self::Mcp => "mcp",
        }
    }
    fn parse(value: &str) -> Option<Self> {
        match value {
            "command" => Some(Self::Command),
            "terminal" => Some(Self::Terminal),
            "mcp" => Some(Self::Mcp),
            _ => None,
        }
    }
}

const PREFIXES: [&str; 3] = ["command:", "terminal:", "mcp:"];
/// Live program sessions one manager keeps.
pub(crate) const MAX_SESSIONS: usize = 32;
/// A session unused this long is closed.
const IDLE_CLOSE: Duration = Duration::from_secs(30 * 60);
/// Terminal columns and rows when `connect` names no size.
const TERMINAL_SIZE: (u16, u16) = (80, 24);

/// Whether a public tool call addresses a program target.
pub(crate) fn selected(name: &str, args: &Value) -> bool {
    match name {
        "connect" => args["kind"]
            .as_str()
            .is_some_and(|kind| Kind::parse(kind).is_some()),
        "act" | "observe" | "status" | "wait" | "disconnect" => args["targetId"]
            .as_str()
            .is_some_and(|target| PREFIXES.iter().any(|prefix| target.starts_with(prefix))),
        _ => false,
    }
}

/// The manager-internal name of a program call.
pub(crate) fn translate(name: &str, args: Value) -> Result<(String, Value)> {
    schema::validate(name, &args)?;
    Ok((format!("program_{name}"), args))
}

/// Whether the manager handles `name` as a program call.
pub(crate) fn handles(name: &str) -> bool {
    matches!(
        name,
        "program_connect"
            | "program_act"
            | "program_observe"
            | "program_status"
            | "program_wait"
            | "program_disconnect"
    )
}

/// Parses a signal name such as `INT`, `SIGTERM` or `15`.
pub(crate) fn signal_number(name: &str) -> std::result::Result<i32, String> {
    let upper = name.to_ascii_uppercase();
    let bare = upper.strip_prefix("SIG").unwrap_or(&upper);
    #[cfg(unix)]
    let table: &[(&str, i32)] = &[
        ("HUP", libc::SIGHUP),
        ("INT", libc::SIGINT),
        ("QUIT", libc::SIGQUIT),
        ("KILL", libc::SIGKILL),
        ("TERM", libc::SIGTERM),
        ("USR1", libc::SIGUSR1),
        ("USR2", libc::SIGUSR2),
        ("WINCH", libc::SIGWINCH),
        ("CONT", libc::SIGCONT),
        ("STOP", libc::SIGSTOP),
        ("TSTP", libc::SIGTSTP),
    ];
    #[cfg(windows)]
    let table: &[(&str, i32)] = &[("INT", 2), ("TERM", 15), ("KILL", 9)];
    if let Ok(number) = bare.parse::<i32>()
        && table.iter().any(|(_, n)| *n == number)
    {
        return Ok(number);
    }
    table
        .iter()
        .find(|(n, _)| *n == bare)
        .map(|(_, number)| *number)
        .ok_or_else(|| {
            format!(
                "unknown signal `{name}`; use one of {}",
                table.iter().map(|(n, _)| *n).collect::<Vec<_>>().join(", ")
            )
        })
}

/// How a program ended.
#[derive(Clone, Debug, Default, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Exit {
    pub(crate) code: Option<i32>,
    pub(crate) signal: Option<i32>,
    /// Testrun stopped the program (disconnect, deadline or kill).
    pub(crate) killed: bool,
    pub(crate) violations: Vec<Violation>,
    pub(crate) leftovers: Vec<crate::isolation::group::Leftover>,
    pub(crate) duration_ms: u64,
}

impl Exit {
    pub(crate) fn describe_status(&self) -> String {
        match (self.code, self.signal) {
            (Some(code), _) => format!("exit code {code}"),
            (None, Some(signal)) => format!("signal {signal}"),
            _ => "an unknown status".into(),
        }
    }
}

/// State every program kind shares: output, exit and change notification.
pub(crate) struct Shared {
    pub(crate) state: Mutex<State>,
    changed: tokio::sync::watch::Sender<u64>,
}

pub(crate) struct State {
    pub(crate) transcript: Transcript,
    /// The position after the newest output any result returned. It belongs
    /// to the program, not to a client, because each CLI call is a new client.
    returned: u64,
    pub(crate) exit: Option<Exit>,
    pub(crate) last_output: Instant,
}

impl State {
    /// Reads output that a result returns.
    fn read_for_result(&mut self, after: u64, limit: usize) -> transcript::Read {
        let read = self.transcript.read(after, limit);
        self.returned = self.returned.max(read.next);
        read
    }
}

impl Shared {
    pub(crate) fn new() -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(State {
                transcript: Transcript::default(),
                returned: 1,
                exit: None,
                last_output: Instant::now(),
            }),
            changed: tokio::sync::watch::channel(0).0,
        })
    }
    pub(crate) fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
    /// Records output and wakes waiters.
    pub(crate) fn output(&self, source: transcript::Source, bytes: &[u8]) {
        {
            let mut state = self.lock();
            state.transcript.push(source, bytes);
            state.last_output = Instant::now();
        }
        self.notify();
    }
    pub(crate) fn exited(&self, exit: Exit) {
        self.lock().exit = Some(exit);
        self.notify();
    }
    /// Records that Testrun is ending the program; the exit monitor keeps
    /// the flag when it records the real exit.
    pub(crate) fn mark_killed(&self) {
        let mut state = self.lock();
        if state.exit.is_none() {
            state.exit = Some(Exit {
                killed: true,
                ..Exit::default()
            });
        }
    }
    pub(crate) fn notify(&self) {
        self.changed.send_modify(|n| *n = n.wrapping_add(1));
    }
    pub(crate) fn subscribe(&self) -> tokio::sync::watch::Receiver<u64> {
        self.changed.subscribe()
    }
    /// Waits until `check` returns a value or `deadline` passes.
    pub(crate) async fn until<T>(
        &self,
        deadline: Instant,
        mut check: impl FnMut(&State) -> Option<T>,
    ) -> Option<T> {
        let mut changes = self.subscribe();
        loop {
            changes.borrow_and_update();
            if let Some(value) = check(&self.lock()) {
                return Some(value);
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return None;
            }
            if !matches!(
                tokio::time::timeout(remaining, changes.changed()).await,
                Ok(Ok(()))
            ) {
                return check(&self.lock());
            }
        }
    }
}

/// The run a session or goal works in: project, run root, fixture and
/// environment additions. A goal's steps share one context.
pub(crate) struct Context {
    pub(crate) project: CliProject,
    root: Mutex<Option<Arc<RunRoot>>>,
    pub(crate) root_path: PathBuf,
    pub(crate) binaries: binary::Binaries,
    pub(crate) fixture: Option<crate::fixture::Prepared>,
    pub(crate) clone_method: &'static str,
    pub(crate) services: tokio::sync::Mutex<crate::fixture::service::Services>,
    pub(crate) env: Mutex<BTreeMap<String, String>>,
    pub(crate) cwd: Mutex<PathBuf>,
    pub(crate) build: bool,
}

/// The run-root parent under the data root.
pub(crate) fn runs_root() -> Result<PathBuf> {
    runs_root_at(&crate::managed::data_root()?)
}

fn runs_root_at(root: &Path) -> Result<PathBuf> {
    // RunRoot creates its parents too. Prepare the shared manager root first,
    // or the suite makes it public and its first device connection refuses it.
    let root = canonic_supervisor_kit::endpoint::prepare_directory(root)
        .map_err(|error| canonic_testrun_host::runtime_error::failure(&error))?;
    Ok(root.join("cli").join("runs"))
}

impl Context {
    /// Creates a run root, prepares and clones the fixture and starts
    /// service fixtures.
    pub(crate) async fn create(
        project: CliProject,
        fixture: Option<(&str, &[(String, String)])>,
        services: crate::fixture::service::Services,
        binaries: binary::Binaries,
        build: bool,
        label: &str,
    ) -> Result<Arc<Self>> {
        let base = runs_root()?;
        sweep_runs(&base, &project);
        let prepared = match fixture {
            Some((name, params)) => {
                Some(crate::fixture::prepare(&project, name, params, &binaries).await?)
            }
            None => None,
        };
        let root = RunRoot::create(&base, label)?;
        let clone_method = root.populate(prepared.as_ref().map(|p| p.tree.as_path()))?;
        for resolved in binaries.declared_all(&project, build).await? {
            if let Some(name) = &resolved.name {
                root.link_binary(name, &resolved.path)?;
            }
        }
        let root_path = root.path().to_owned();
        let cwd = root.work();
        Ok(Arc::new(Self {
            project,
            root: Mutex::new(Some(Arc::new(root))),
            root_path,
            binaries,
            fixture: prepared,
            clone_method,
            services: tokio::sync::Mutex::new(services),
            env: Mutex::new(BTreeMap::new()),
            cwd: Mutex::new(cwd),
            build,
        }))
    }
    pub(crate) fn work(&self) -> PathBuf {
        self.root_path.join("work")
    }
    pub(crate) fn cwd(&self) -> PathBuf {
        self.cwd
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }
    /// Changes the working directory, which must stay in the run root.
    pub(crate) fn set_cwd(&self, relative: &str) -> Result<()> {
        let next = self.cwd().join(relative);
        let resolved = next.canonicalize().map_err(|_| {
            Error::invalid(format!(
                "Directory `{relative}` does not exist in the run root"
            ))
        })?;
        let root = self
            .root_path
            .canonicalize()
            .unwrap_or_else(|_| self.root_path.clone());
        if !resolved.starts_with(&root) || !resolved.is_dir() {
            return Err(Error::invalid(format!(
                "`{relative}` must be a directory inside the run root"
            )));
        }
        *self
            .cwd
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = resolved;
        Ok(())
    }
    /// Removes the run root, or keeps it and returns its path.
    pub(crate) fn finish(&self, keep: bool) -> Option<PathBuf> {
        let root = self
            .root
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()?;
        // A process still starting holds the root; its drop removes it.
        let root = Arc::try_unwrap(root).ok()?;
        if keep {
            Some(root.keep())
        } else {
            let _ = root.remove();
            None
        }
    }
    /// Values the redactor replaces with built-in placeholders.
    pub(crate) fn redaction(&self) -> crate::snapshot::Redaction {
        let home = self
            .root_path
            .join(match self.project.config.environment.home {
                config::HomeMode::Seeded => "home",
                config::HomeMode::Strict => "home-absent",
            });
        let mut redaction = crate::snapshot::Redaction::new(&self.project.config.redact);
        redaction.path("[CWD]", &self.cwd());
        redaction.path("[HOME]", &home);
        redaction.path("[TMP]", &self.root_path.join("tmp"));
        redaction.path("[ROOT]", &self.root_path);
        redaction.add_host_home();
        redaction
    }
    /// Starts one process of `kind` for `argv` in this context.
    /// Extra variables apply to this invocation only, within the isolation policy.
    pub(crate) async fn prepare(
        &self,
        kind: Kind,
        argv: Vec<String>,
        variables: BTreeMap<String, String>,
    ) -> Result<(crate::isolation::Prepared, binary::Resolved)> {
        let (program, args) = argv
            .split_first()
            .ok_or_else(|| Error::invalid("Name a program"))?;
        let resolved = self
            .binaries
            .resolve(&self.project, program, self.build)
            .await?;
        let mut full = vec![resolved.path.to_string_lossy().into_owned()];
        full.extend(args.iter().cloned());
        let services = self.services.lock().await;
        let mut extra = self
            .fixture
            .as_ref()
            .map(|f| f.env.clone())
            .unwrap_or_default();
        extra.extend(services.env());
        extra.extend(
            self.env
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clone(),
        );
        extra.extend(variables);
        let profile = match kind {
            Kind::Command => crate::isolation::Profile::Command,
            Kind::Mcp => crate::isolation::Profile::Mcp,
            Kind::Terminal => crate::isolation::Profile::Terminal,
        };
        let root = self
            .root
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
            .ok_or_else(|| Error::new("TARGET_CLOSED", "The run root was already removed"))?;
        let request = crate::isolation::Request {
            argv: full,
            root: &root,
            spec: &self.project.config.environment,
            profile,
            extra: &extra,
            writable: self.project.writable(),
            ports: services.ports(),
            binary_dirs: resolved
                .path
                .parent()
                .map(Path::to_owned)
                .into_iter()
                .collect(),
            cwd: self.cwd(),
        };
        let prepared = crate::isolation::prepare(request).await?;
        Ok((prepared, resolved))
    }
}

/// Sweeps kept run roots by the project's retention once per process.
fn sweep_runs(base: &Path, project: &CliProject) {
    static SWEPT: std::sync::Once = std::sync::Once::new();
    let days = u64::from(project.config.suite.keep_failed_days.unwrap_or(7));
    let base = base.to_owned();
    SWEPT.call_once(move || {
        crate::isolation::root::sweep(&base, Duration::from_secs(days * 24 * 3600));
    });
}

/// The process behind a session.
pub(crate) enum Driver {
    Command(command::Process),
    Terminal(terminal::Terminal),
    Mcp(mcp::Client),
}

/// One connected program.
pub(crate) struct Session {
    pub(crate) id: String,
    pub(crate) kind: Kind,
    pub(crate) context: Arc<Context>,
    pub(crate) shared: Arc<Shared>,
    pub(crate) driver: Driver,
    pub(crate) binary: Option<binary::Resolved>,
    pub(crate) applied: crate::isolation::Applied,
    /// The guard and proxy findings of this start, shared with the live
    /// monitor so `status` shows blocked writes and connections before exit.
    findings: Findings,
    pub(crate) env: Value,
    pub(crate) removed_env: Vec<String>,
    pub(crate) recorder: record::Recorder,
    pub(crate) started: Instant,
    used: Mutex<Instant>,
    owns_context: bool,
}

/// What `connect` asks for.
#[derive(Clone, Debug, Default)]
pub(crate) struct Launch {
    pub(crate) env: BTreeMap<String, String>,
    pub(crate) argv: Vec<String>,
    pub(crate) url: Option<String>,
    pub(crate) headers: BTreeMap<String, String>,
    pub(crate) size: Option<(u16, u16)>,
    pub(crate) stdin: Option<Vec<u8>>,
    pub(crate) protocol: Option<String>,
}

impl Session {
    /// Starts a program of `kind` in `context`.
    pub(crate) async fn start(
        id: String,
        kind: Kind,
        context: Arc<Context>,
        mut launch: Launch,
        owns_context: bool,
    ) -> Result<Arc<Self>> {
        let shared = Shared::new();
        let (driver, binary, applied, findings, env, removed_env) = if let (Kind::Mcp, Some(url)) =
            (kind, &launch.url)
        {
            let client = mcp::Client::connect_http(
                url,
                &launch.headers,
                launch.protocol.as_deref(),
                shared.clone(),
            )
            .await?;
            let applied = crate::isolation::Applied {
                tier: "remote",
                write_guard: "off",
                violation_reporting: false,
                network: "unrestricted",
                reason: Some("an HTTP MCP server runs outside Testrun's isolation".into()),
            };
            (
                Driver::Mcp(client),
                None,
                applied,
                Findings::default(),
                json!({}),
                Vec::new(),
            )
        } else {
            let (prepared, resolved) = context
                .prepare(kind, launch.argv.clone(), std::mem::take(&mut launch.env))
                .await?;
            let applied = prepared.applied.clone();
            // The driver takes `prepared`; this clone shares its list.
            let findings = prepared.findings.clone();
            let env = prepared.describe_env();
            let removed = crate::isolation::environment::removed_names(&prepared.env);
            let driver = match kind {
                Kind::Command => Driver::Command(
                    command::Process::spawn(prepared, launch.stdin.clone(), shared.clone()).await?,
                ),
                Kind::Terminal => {
                    let (cols, rows) = launch.size.unwrap_or(TERMINAL_SIZE);
                    Driver::Terminal(terminal::Terminal::spawn(
                        prepared,
                        cols,
                        rows,
                        shared.clone(),
                        context.project.config.terminal,
                    )?)
                }
                Kind::Mcp => Driver::Mcp(
                    mcp::Client::connect_stdio(
                        prepared,
                        launch.protocol.as_deref(),
                        shared.clone(),
                    )
                    .await?,
                ),
            };
            (driver, Some(resolved), applied, findings, env, removed)
        };
        let session = Arc::new(Self {
            id,
            kind,
            context,
            shared,
            driver,
            binary,
            applied,
            findings,
            env,
            removed_env,
            recorder: record::Recorder::new(kind, &launch),
            started: Instant::now(),
            used: Mutex::new(Instant::now()),
            owns_context,
        });
        Ok(session)
    }

    fn touch(&self) {
        *self
            .used
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Instant::now();
    }
    fn idle_for(&self) -> Duration {
        self.used
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .elapsed()
    }

    /// The connect result, with the host user's home as `[HOST_HOME]`.
    pub(crate) fn describe(&self) -> Value {
        let mut result = json!({
            "targetId":self.id,"kind":self.kind,"state":self.state(),
            "binary":self.binary.as_ref().map(binary::Resolved::describe),
            "fixture":self.context.fixture.as_ref().map(crate::fixture::Prepared::describe),
            "clone":self.context.clone_method,
            "services":self.context.services.try_lock().map(|services| services.describe()).ok(),
            "runRoot":self.context.root_path,
            "cwd":self.context.cwd(),
            "isolation":self.applied,
            "environment":self.env,
            "removedEnvironment":{"names":self.removed_env.iter().take(16).collect::<Vec<_>>(),"total":self.removed_env.len()},
            "project":self.context.project.describe(),
        });
        crate::snapshot::Redaction::host_home().apply_paths_to(&mut result);
        result
    }

    fn state(&self) -> &'static str {
        self.state_of(&self.shared.lock())
    }

    /// Findings reported so far, before the program exits.
    pub(crate) fn live_violations(&self) -> Vec<Violation> {
        self.findings.snapshot()
    }

    /// Performs one action.
    pub(crate) async fn act(&self, action: &Value) -> Result<Value> {
        self.touch();
        let result = self.dispatch(action).await;
        if result.is_ok() {
            self.recorder.act(action);
        }
        result
    }

    async fn dispatch(&self, action: &Value) -> Result<Value> {
        let kind = action["action"].as_str().unwrap_or_default();
        match (&self.driver, kind) {
            (Driver::Command(process), "type" | "paste") => {
                process
                    .write(action["text"].as_str().unwrap_or_default().as_bytes())
                    .await
            }
            (Driver::Command(process), "close_stdin") => process.close_stdin().await,
            (Driver::Command(process), "signal") => process.signal(signal(action)?),
            (Driver::Terminal(terminal), "type") => {
                terminal.write(action["text"].as_str().unwrap_or_default().as_bytes())
            }
            (Driver::Terminal(terminal), "paste") => {
                terminal.paste(action["text"].as_str().unwrap_or_default())
            }
            (Driver::Terminal(terminal), "press") => terminal.press(&strings(&action["keys"])),
            (Driver::Terminal(terminal), "resize") => {
                terminal.resize(dimension(&action["cols"])?, dimension(&action["rows"])?)
            }
            (Driver::Terminal(terminal), "signal") => terminal.signal(signal(action)?),
            (Driver::Terminal(terminal), "click") => terminal.click(
                action["text"].as_str().unwrap_or_default(),
                action["nth"].as_u64().unwrap_or(1) as usize,
            ),
            (Driver::Mcp(client), "mcp_request") => {
                client
                    .request(
                        action["method"].as_str().unwrap_or_default(),
                        action.get("params").cloned(),
                        timeout(action),
                    )
                    .await
            }
            (Driver::Mcp(client), "mcp_call") => {
                client
                    .call_tool(
                        action["tool"].as_str().unwrap_or_default(),
                        action.get("arguments").cloned().unwrap_or(json!({})),
                        timeout(action),
                    )
                    .await
            }
            (Driver::Mcp(client), "mcp_list") => {
                client
                    .list_all(action["what"].as_str().unwrap_or_default(), timeout(action))
                    .await
            }
            (Driver::Mcp(client), "mcp_answer") => client.answer(
                action["decision"].as_str().unwrap_or("accept"),
                action.get("content").cloned(),
            ),
            (_, other) => Err(Error::invalid(format!(
                "A {} target does not accept `{other}`; see the act schema for its actions",
                self.kind.name()
            ))),
        }
    }

    /// The current screen text of a terminal target.
    pub(crate) fn screen_text(&self) -> Option<String> {
        match &self.driver {
            Driver::Terminal(terminal) => Some(terminal.text()),
            _ => None,
        }
    }

    /// A fresh observation with at most `limit` bytes of output.
    fn observe(
        &self,
        output: Output<'_>,
        limit: usize,
        capture: bool,
    ) -> Result<(Value, Option<(capture::Frame, u64)>)> {
        self.touch();
        if capture && self.kind == Kind::Mcp {
            return Err(Error::invalid(
                "Only terminal and command targets have a screenshot",
            ));
        }
        let mut frame = None;
        let mut state = self.shared.lock();
        if capture && self.kind == Kind::Command {
            let log = &state.transcript;
            frame = Some(capture::synthetic(
                &log.stdout,
                &log.stderr,
                &log.pipe_overflow,
                self.context.project.config.terminal,
            )?);
        }
        let newest_since = |since: u64| {
            let newest = state.transcript.tail_start(limit);
            (newest.max(since), newest > since)
        };
        let (after, left_out) = match output {
            Output::After(cursor) => (state.transcript.position(&self.id, cursor)?, false),
            Output::Newest => newest_since(1),
            Output::Unreturned => newest_since(state.returned),
        };
        // An unsuccessful capture must not consume output for the next wait.
        let read = if capture {
            state.transcript.read(after, limit)
        } else {
            state.read_for_result(after, limit)
        };
        let mut observation = json!({
            "targetId":self.id,"kind":self.kind,"state":self.state_of(&state),
            "output":{"text":read.text,"entries":read.entries,"truncatedBefore":read.skipped || left_out,"more":read.more},
            "nextCursor":state.transcript.cursor(&self.id, read.next),
            "noOutput":read.entries.is_empty(),
            "exit":state.exit,
        });
        drop(state);
        match &self.driver {
            Driver::Terminal(terminal) => {
                let (screen, picture) = terminal.screen(capture)?;
                observation["screen"] = screen;
                frame = picture;
            }
            Driver::Mcp(client) => observation["mcp"] = client.status(),
            Driver::Command(_) => {}
        }
        self.recorder.observed(&observation);
        Ok((observation, frame.map(|f| (f, read.next))))
    }

    fn state_of(&self, state: &State) -> &'static str {
        match &state.exit {
            None => "running",
            Some(exit) if exit.killed => "killed",
            Some(_) => "exited",
        }
    }

    /// Waits inside the server for a condition and returns the matching
    /// observation. Its output starts after `cursor`, or without one where
    /// earlier results ended.
    pub(crate) async fn wait(
        &self,
        condition: &WaitFor,
        timeout: Duration,
        cursor: Option<&str>,
        limit: usize,
    ) -> Result<Value> {
        self.touch();
        let deadline = Instant::now() + timeout;
        let start = match cursor {
            Some(cursor) => self.shared.lock().transcript.position(&self.id, cursor)?,
            None => match condition {
                // Text and regex search output already shown plus the screen.
                WaitFor::Text(_) | WaitFor::Regex(_) => 1,
                _ => self.shared.lock().transcript.end(),
            },
        };
        let began = self.shared.lock().transcript.end();
        let matched: Option<Value> = match condition {
            WaitFor::Message(method) => match &self.driver {
                Driver::Mcp(client) => client.wait_message(method, deadline).await,
                _ => return Err(Error::invalid("Only mcp targets wait for messages")),
            },
            // Idle needs a quiet period, which no change announces.
            WaitFor::Idle(idle) => self.wait_idle(*idle, deadline).await,
            WaitFor::Text(_) | WaitFor::Regex(_) | WaitFor::Exit(_) => {
                // Some(true): met; Some(false): the program ended without it.
                let met = self
                    .shared
                    .until(deadline, |state| {
                        let met = match condition {
                            WaitFor::Exit(code) => state.exit.as_ref().is_some_and(|exit| {
                                code.is_none_or(|code| exit.code == Some(code))
                            }),
                            // Terminals match the emulated screen, never raw
                            // bytes; the reader never holds the parser while
                            // taking this state lock, so the order is safe.
                            _ => match self.screen_text() {
                                Some(screen) => text_matches(condition, &screen),
                                None => text_matches(
                                    condition,
                                    &state.transcript.read(start, usize::MAX).text,
                                ),
                            },
                        };
                        if met {
                            Some(true)
                        } else if state.exit.is_some() {
                            Some(false)
                        } else {
                            None
                        }
                    })
                    .await;
                // A terminal's screen can satisfy text without new output,
                // for example after a redraw; check it outside the lock.
                let met = match met {
                    Some(true) => true,
                    _ => self
                        .screen_text()
                        .is_some_and(|screen| text_matches(condition, &screen)),
                };
                met.then_some(Value::Null)
            }
        };
        let output = cursor.map_or(Output::Unreturned, Output::After);
        let (mut observation, _) = self.observe(output, limit, false)?;
        let (outcome, exit) = {
            let state = self.shared.lock();
            let outcome = match (&matched, &state.exit) {
                (Some(_), _) => "settled",
                (None, None) => "still_running",
                (None, Some(exit)) if exit.killed || exit.signal.is_some() => "killed",
                (None, Some(_)) => "exited",
            };
            (outcome, state.exit.clone())
        };
        let no_output = !self.shared.lock().transcript.has_output_since(began);
        observation["outcome"] = json!(outcome);
        observation["matched"] = json!(matched.is_some());
        observation["noOutputDuringWait"] = json!(no_output);
        if let Some(message) = matched.filter(|m| !m.is_null()) {
            observation["message"] = message;
        }
        if outcome != "settled" {
            observation["exit"] = json!(exit);
        }
        self.recorder.waited(condition, outcome == "settled");
        Ok(observation)
    }

    async fn wait_idle(&self, idle: Duration, deadline: Instant) -> Option<Value> {
        loop {
            let quiet = {
                let state = self.shared.lock();
                if state.exit.is_some() {
                    return Some(json!(null));
                }
                state.last_output.elapsed()
            };
            if quiet >= idle {
                return Some(json!(null));
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return None;
            }
            tokio::time::sleep((idle - quiet).min(remaining)).await;
        }
    }

    /// The status result, with the host user's home as `[HOST_HOME]`.
    pub(crate) fn status(&self) -> Value {
        let state = self.shared.lock();
        let mut status = json!({
            "targetId":self.id,"kind":self.kind,"state":self.state_of(&state),
            "exit":state.exit,"runningMs":self.started.elapsed().as_millis() as u64,
            "idleMs":self.idle_for().as_millis() as u64,"outputBytes":state.transcript.stdout.len() + state.transcript.stderr.len(),
            "binary":self.binary.as_ref().map(binary::Resolved::describe),
            "isolation":self.applied,"runRoot":self.context.root_path,
            "violations":self.findings.snapshot(),
            "recordedActions":self.recorder.len(),
        });
        drop(state);
        if let Driver::Mcp(client) = &self.driver {
            status["mcp"] = client.status();
        }
        crate::snapshot::Redaction::host_home().apply_paths_to(&mut status);
        status
    }

    /// Stops the program, settles evidence and removes the run root unless
    /// `keep` is set.
    pub(crate) async fn close(&self, keep: bool) -> Value {
        match &self.driver {
            Driver::Command(process) => process.stop().await,
            Driver::Terminal(terminal) => terminal.stop().await,
            Driver::Mcp(client) => client.stop().await,
        }
        let exit = self.shared.lock().exit.clone();
        let kept = if self.owns_context {
            self.context.finish(keep)
        } else {
            None
        };
        json!({"targetId":self.id,"state":"closed","closed":true,"exit":exit,"keptRoot":kept})
    }
}

/// Which output an observation returns.
enum Output<'a> {
    /// Output after an earlier `nextCursor`.
    After(&'a str),
    /// The newest output, whether or not a result already returned it.
    Newest,
    /// The newest output that no result has returned.
    Unreturned,
}

/// Leaves out the output a wait result repeats. A terminal's screen already
/// shows its output, whose raw bytes grow with every redraw.
fn compact(observation: &mut Value) {
    let Some(result) = observation.as_object_mut() else {
        return;
    };
    if let Some(screen) = result.get_mut("screen").and_then(Value::as_object_mut) {
        screen.remove("styles");
        result.remove("output");
    } else if let Some(output) = result.get_mut("output").and_then(Value::as_object_mut) {
        output.remove("entries");
    }
}

fn text_matches(condition: &WaitFor, text: &str) -> bool {
    match condition {
        WaitFor::Text(needle) => text.contains(needle.as_str()),
        WaitFor::Regex(pattern) => pattern.is_match(text),
        _ => false,
    }
}

/// Whether a refused action may have sent input. These refusals happen
/// before anything reaches the program; any other error may follow input.
fn may_have_dispatched(error: &Error) -> bool {
    !matches!(
        error.code.as_str(),
        "INVALID_ARGUMENT"
            | "PROGRAM_EXITED"
            | "MOUSE_DISABLED"
            | "TEXT_NOT_FOUND"
            | "TERMINAL_RESIZE"
    )
}

fn strings(value: &Value) -> Vec<String> {
    value
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|v| v.as_str().map(str::to_owned))
        .collect()
}

fn dimension(value: &Value) -> Result<u16> {
    value
        .as_u64()
        .and_then(|v| u16::try_from(v).ok())
        .filter(|v| (2..=1000).contains(v))
        .ok_or_else(|| Error::invalid("cols and rows must be between 2 and 1000"))
}

fn signal(action: &Value) -> Result<i32> {
    signal_number(action["signal"].as_str().unwrap_or_default()).map_err(Error::invalid)
}

fn read_limit(args: &Value) -> usize {
    args["limit"]
        .as_u64()
        .map_or(transcript::READ_DEFAULT, |limit| limit as usize)
}

fn timeout(action: &Value) -> Duration {
    Duration::from_millis(action["timeoutMs"].as_u64().unwrap_or(30_000))
}

/// The last `limit` bytes of `text`, starting on a character boundary.
pub(crate) fn tail(text: &str, limit: usize) -> &str {
    &text[text.ceil_char_boundary(text.len().saturating_sub(limit))..]
}

/// A wait condition.
#[derive(Clone, Debug)]
pub(crate) enum WaitFor {
    Text(String),
    Regex(regex::Regex),
    Idle(Duration),
    Exit(Option<i32>),
    Message(String),
}

impl WaitFor {
    /// Parses the wait arguments of a program target.
    pub(crate) fn from_args(args: &Value) -> Result<Self> {
        let conditions = [
            args.get("text")
                .map(|v| v.as_str().map(|t| Self::Text(t.to_owned()))),
            args.get("regex").map(|v| {
                v.as_str()
                    .and_then(|r| regex::Regex::new(r).ok())
                    .map(Self::Regex)
            }),
            args.get("idleMs")
                .map(|v| v.as_u64().map(|ms| Self::Idle(Duration::from_millis(ms)))),
            args.get("exit").map(|v| match v {
                Value::Bool(true) => Some(Self::Exit(None)),
                Value::Number(n) => n
                    .as_i64()
                    .and_then(|c| i32::try_from(c).ok())
                    .map(|c| Self::Exit(Some(c))),
                _ => None,
            }),
            args.get("message")
                .map(|v| v.as_str().map(|m| Self::Message(m.to_owned()))),
        ];
        let mut present = conditions.into_iter().flatten();
        match (present.next(), present.next()) {
            (Some(Some(condition)), None) => Ok(condition),
            (Some(None), None) => Err(Error::invalid(
                "The wait condition is invalid; check its value",
            )),
            (None, _) => Err(Error::invalid(
                "Give one wait condition: text, regex, idleMs, exit or message",
            )),
            (Some(_), Some(_)) => Err(Error::invalid("Give exactly one wait condition")),
        }
    }
}

/// Live program sessions in the manager.
#[derive(Default)]
pub(crate) struct Owners {
    sessions: Mutex<BTreeMap<String, Arc<Session>>>,
}

impl Owners {
    fn get(&self, args: &Value) -> Result<Arc<Session>> {
        let id = args["targetId"].as_str().unwrap_or_default();
        self.sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(id)
            .cloned()
            .ok_or_else(|| {
                Error::new(
                    "NOT_CONNECTED",
                    format!("{id} is not connected; connect it again"),
                )
                .details(json!({"targetId":id,"nextAction":"connect"}))
            })
    }
    /// Whether any session keeps the manager running.
    pub(crate) fn active(&self) -> bool {
        !self
            .sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .is_empty()
    }
    /// Closes sessions idle longer than the idle limit, or every session
    /// while the manager drains.
    pub(crate) async fn close_idle(&self, draining: bool) {
        let limit = if draining { Duration::ZERO } else { IDLE_CLOSE };
        let idle: Vec<Arc<Session>> = {
            let mut sessions = self
                .sessions
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let ids: Vec<String> = sessions
                .iter()
                .filter(|(_, s)| s.idle_for() >= limit)
                .map(|(id, _)| id.clone())
                .collect();
            ids.iter().filter_map(|id| sessions.remove(id)).collect()
        };
        for session in idle {
            session.close(false).await;
        }
    }
    /// Closes every session, for manager exit.
    pub(crate) async fn close_all(&self) {
        let all: Vec<Arc<Session>> = std::mem::take(
            &mut *self
                .sessions
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        )
        .into_values()
        .collect();
        for session in all {
            session.close(false).await;
        }
    }
    /// Runs one manager-side program call.
    pub(crate) async fn call(&self, name: &str, args: Value) -> Result<Value> {
        self.close_idle(false).await;
        match name {
            "program_connect" => self.connect(args).await,
            "program_act" => {
                let session = self.get(&args)?;
                let mut results = Vec::new();
                for (index, action) in args["actions"].as_array().into_iter().flatten().enumerate()
                {
                    match session.act(action).await {
                        Ok(result) => results.push(json!({"index":index,"action":action["action"],"ok":true,"result":result})),
                        Err(error) => {
                            let dispatched = may_have_dispatched(&error);
                            return Err(error.details(json!({"index":index,"completed":results,"dispatched":dispatched})));
                        }
                    }
                }
                Ok(json!({"targetId":session.id,"results":results,"state":session.state()}))
            }
            "program_observe" => {
                let session = self.get(&args)?;
                let output = args["cursor"]
                    .as_str()
                    .map_or(Output::Newest, Output::After);
                let (mut observation, frame) =
                    session.observe(output, read_limit(&args), args["screenshot"] == true)?;
                if let Some((frame, next)) = frame {
                    let mut screenshot = frame.save().await?;
                    let mut state = session.shared.lock();
                    state.returned = state.returned.max(next);
                    if let Some(attachment) = screenshot
                        .as_object_mut()
                        .and_then(|fields| fields.remove("attachment"))
                    {
                        observation["attachment"] = attachment;
                    }
                    observation["screenshot"] = screenshot;
                }
                Ok(observation)
            }
            "program_wait" => {
                let session = self.get(&args)?;
                let condition = WaitFor::from_args(&args)?;
                let timeout = Duration::from_millis(args["timeoutMs"].as_u64().unwrap_or(10_000));
                let mut observation = session
                    .wait(
                        &condition,
                        timeout,
                        args["cursor"].as_str(),
                        read_limit(&args),
                    )
                    .await?;
                if args["compact"] == true {
                    compact(&mut observation);
                }
                Ok(observation)
            }
            "program_status" => Ok(self.get(&args)?.status()),
            "program_disconnect" => {
                let id = args["targetId"].as_str().unwrap_or_default().to_owned();
                let session = self
                    .sessions
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .remove(&id);
                let Some(session) = session else {
                    return Ok(json!({"targetId":id,"state":"closed","closed":true}));
                };
                // A refused save (existing file, wrong extension, invalid
                // recording, I/O) must not drop the session unclosed: that
                // leaves the program running while dropping the context
                // deletes its run root under it. Put it back so the caller
                // can save elsewhere or disconnect without saving.
                let saved = match args["saveGoal"].as_str() {
                    Some(path) => {
                        match session.recorder.save(&session, path) {
                            Ok(saved) => Some(saved),
                            Err(error) => {
                                self.sessions
                                    .lock()
                                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                                    .insert(id.clone(), session);
                                return Err(error.details(json!({"targetId":id,"connected":true,"nextAction":"disconnect"})));
                            }
                        }
                    }
                    None => None,
                };
                let mut result = session
                    .close(args["keepRoot"].as_bool().unwrap_or(false))
                    .await;
                result["savedGoal"] = json!(saved);
                Ok(result)
            }
            _ => Err(Error::new("TOOL_NOT_FOUND", "Unknown program call")),
        }
    }

    async fn connect(&self, args: Value) -> Result<Value> {
        self.connect_owned(args, uuid::Uuid::new_v4()).await
    }

    pub(crate) async fn connect_owned(&self, args: Value, generation: uuid::Uuid) -> Result<Value> {
        if self
            .sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .len()
            >= MAX_SESSIONS
        {
            return Err(Error::new(
                "TARGET_LIMIT",
                format!("At most {MAX_SESSIONS} programs can be connected; disconnect one first"),
            ));
        }
        let kind = Kind::parse(args["kind"].as_str().unwrap_or_default())
            .ok_or_else(|| Error::invalid("Unknown kind"))?;
        if args.get("waitMs").is_some() && kind != Kind::Command {
            return Err(Error::invalid("waitMs requires kind command"));
        }
        let launch = launch_from(&args)?;
        let root = match args["root"].as_str() {
            Some(root) => PathBuf::from(root),
            None => match launch.argv.first().map(PathBuf::from) {
                Some(program) if program.is_absolute() => {
                    program.parent().map(Path::to_owned).unwrap_or_default()
                }
                _ if launch.url.is_some() => std::env::temp_dir(),
                _ => {
                    return Err(Error::invalid(
                        "Give root, the absolute project directory, or an absolute program path",
                    ));
                }
            },
        };
        let project = config::load(
            &root,
            args["config"].as_str().map(Path::new),
            args["project"].as_str(),
            config::PROGRAMS,
        )?;
        let params: Vec<(String, String)> = args["params"]
            .as_object()
            .into_iter()
            .flatten()
            .map(|(k, v)| (k.clone(), v.as_str().unwrap_or_default().to_owned()))
            .collect();
        let mut services = crate::fixture::service::Services::default();
        for name in strings(&args["services"]) {
            services.ensure(&project, &name).await?;
        }
        let fixture = args["fixture"].as_str();
        let context = Context::create(
            project,
            fixture.map(|name| (name, params.as_slice())),
            services,
            binary::Binaries::default(),
            args["build"].as_bool().unwrap_or(true),
            kind.name(),
        )
        .await?;
        if let Some(env) = args["env"].as_object() {
            let mut goal_env = context
                .env
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            for (name, value) in env {
                goal_env.insert(name.clone(), value.as_str().unwrap_or_default().to_owned());
            }
        }
        if let Some(cwd) = args["cwd"].as_str() {
            context.set_cwd(cwd)?;
        }
        let id = format!("{}:{generation}", kind.name());
        let session = match Session::start(id.clone(), kind, context.clone(), launch, true).await {
            Ok(session) => session,
            Err(error) => {
                context.finish(false);
                return Err(error);
            }
        };
        self.sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(id, session.clone());
        Ok(session.connected(&args).await)
    }
}

impl Session {
    async fn connected(&self, args: &Value) -> Value {
        let wait_ms = args["waitMs"].as_u64().unwrap_or(1000).min(10_000);
        if self.kind == Kind::Command && wait_ms > 0 {
            let deadline = Instant::now() + Duration::from_millis(wait_ms);
            self.shared
                .until(deadline, |state| state.exit.as_ref().map(|_| ()))
                .await;
        }
        let mut result = if args["compact"] == true {
            json!({"targetId":self.id,"kind":self.kind,"state":self.state(),"isolation":self.applied,
                "sha256":self.binary.as_ref().map(|binary| &binary.digest)})
        } else {
            self.describe()
        };
        if self.kind == Kind::Command {
            // Read exit and both streams under the same lock, after the pipe pumps settle.
            let mut state = self.shared.lock();
            result["state"] = json!(self.state_of(&state));
            if state.exit.is_some() {
                let read = state.read_for_result(1, 4096);
                result["exit"] = json!(state.exit);
                result["output"] =
                    json!({"entries":read.entries,"truncatedBefore":read.skipped,"more":read.more});
                if read.more {
                    result["nextCursor"] = json!(state.transcript.cursor(&self.id, read.next));
                }
            } else {
                result["next"] = json!({"tool":"wait","arguments":{"targetId":self.id,"exit":true,"timeoutMs":10000}});
            }
        } else if let Driver::Mcp(client) = &self.driver {
            result["mcp"] = client.status();
        }
        result
    }
}

fn launch_from(args: &Value) -> Result<Launch> {
    let mut argv = Vec::new();
    if let Some(program) = args["program"].as_str() {
        argv.push(program.to_owned());
        argv.extend(strings(&args["args"]));
    }
    let url = args["url"].as_str().map(str::to_owned);
    if argv.is_empty() == url.is_none() {
        return Err(Error::invalid(
            "Give program, or url for an HTTP mcp target, but not both",
        ));
    }
    let size = match (&args["size"]["cols"], &args["size"]["rows"]) {
        (Value::Null, Value::Null) => None,
        (cols, rows) => Some((dimension(cols)?, dimension(rows)?)),
    };
    Ok(Launch {
        env: BTreeMap::new(),
        argv,
        url,
        headers: args["headers"]
            .as_object()
            .into_iter()
            .flatten()
            .map(|(k, v)| (k.clone(), v.as_str().unwrap_or_default().to_owned()))
            .collect(),
        size,
        stdin: args["stdin"].as_str().map(|s| s.as_bytes().to_vec()),
        protocol: args["protocol"].as_str().map(str::to_owned),
    })
}

#[cfg(test)]
mod tests;
