//! CLI side of command and exec: admission, lossless output streaming, Ctrl+C and exit status.

#[cfg(target_os = "macos")]
pub(crate) mod agent_terminal;
pub(super) mod batch_exec;
pub(super) mod controls;
mod focus;
pub(crate) mod owned;
mod relay;
pub(super) mod targets;
#[cfg(unix)]
pub(crate) use targets::wait_for_restart;

use super::{Action, Error, Result, base64::decode as decode_output, model, request};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    io::Write,
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

/// Collects the inherited environment for the keys the manager allows.
pub(crate) fn inherited(keys: &Value) -> Result<BTreeMap<String, String>> {
    let mut environment = BTreeMap::new();
    for key in keys
        .as_array()
        .ok_or_else(|| Error::new("protocol_frame", "environment keys missing"))?
    {
        let key = key
            .as_str()
            .ok_or_else(|| Error::new("protocol_frame", "invalid environment key"))?;
        if key == "*" {
            environment.extend(
                shell_environment()?
                    .into_iter()
                    .filter(|(key, _)| crate::execution::process::plan::inheritable(key)),
            );
            continue;
        }
        if let Some(value) = std::env::var_os(key) {
            environment.insert(
                key.to_owned(),
                value.into_string().map_err(|_| {
                    Error::new("runtime_environment", "inherited environment is not UTF-8")
                })?,
            );
        }
    }
    Ok(environment)
}

/// Captures the shell caller's environment, independently of the manager's.
fn shell_environment() -> Result<BTreeMap<String, String>> {
    std::env::vars_os()
        .map(|(key, value)| {
            key.into_string()
                .and_then(|key| value.into_string().map(|value| (key, value)))
                .map_err(|_| {
                    Error::new("runtime_environment", "inherited environment is not UTF-8")
                })
        })
        .collect()
}

/// Maps a finished command to the CLI's exit status.
pub(crate) fn exit_status(result: &Value) -> u8 {
    let command = &result["command"];
    match result["operation"]["phase"].as_str() {
        Some("cancelled") if result["execution"]["reason"] != "workspace_closing" => 130,
        Some("recovery_required") => 1,
        _ if command["failure"] == "timeout" => 124,
        _ => {
            if let Some(code) = command["exit_code"].as_i64() {
                u8::try_from(code.clamp(0, 255)).unwrap_or(1)
            } else if let Some(signal) = command["signal"].as_i64() {
                u8::try_from((128 + signal).clamp(0, 255)).unwrap_or(1)
            } else {
                1
            }
        }
    }
}

/// Restores the local terminal's mode when the shell client ends.
struct RawMode(Option<nix::sys::termios::Termios>);

impl RawMode {
    fn enter() -> Self {
        use nix::sys::termios::{SetArg, cfmakeraw, tcgetattr, tcsetattr};
        let stdin = std::io::stdin();
        let Ok(saved) = tcgetattr(&stdin) else {
            return Self(None);
        };
        let mut raw = saved.clone();
        cfmakeraw(&mut raw);
        if tcsetattr(&stdin, SetArg::TCSANOW, &raw).is_err() {
            return Self(None);
        }
        Self(Some(saved))
    }
}

impl Drop for RawMode {
    fn drop(&mut self) {
        if let Some(saved) = &self.0 {
            let _ = nix::sys::termios::tcsetattr(
                std::io::stdin(),
                nix::sys::termios::SetArg::TCSANOW,
                saved,
            );
        }
    }
}

fn window() -> crate::execution::process::model::Terminal {
    rustix::termios::tcgetwinsize(std::io::stdin())
        .ok()
        .filter(|size| size.ws_row > 0 && size.ws_col > 0)
        .map_or(
            crate::execution::process::model::Terminal {
                rows: 24,
                cols: 80,
                pipe: false,
            },
            |size| crate::execution::process::model::Terminal {
                rows: size.ws_row,
                cols: size.ws_col,
                pipe: false,
            },
        )
}

/// What an agent terminal adds to its shell admission.
#[derive(Clone, Copy)]
struct AgentTerminal<'a> {
    /// The agent kind recorded on the execution, so `agent list` finds it.
    kind: &'a str,
    codex_hook_review: bool,
}

/// Asks the manager to end an execution this client owns and to record why. A
/// stop recorded earlier keeps its own reason. Without a manager that accepts
/// `reason`, closing the owner channel still ends the execution. Returns
/// whether the manager accepted the stop.
fn end_execution(root: &Path, execution: &str, reason: &str) -> bool {
    request(
        root,
        Action::StopExecution {
            execution: execution.to_owned(),
            reason: Some(reason.into()),
        },
        false,
    )
    .is_ok()
}

/// Admits a shell command and attaches to its terminal socket with the token.
#[expect(
    clippy::too_many_arguments,
    reason = "each argument is one independent terminal admission option"
)]
fn admit_shell(
    root: &Path,
    workspace: &str,
    argv: &[String],
    cwd: Option<&str>,
    timeout_ms: Option<u64>,
    binding: Option<&str>,
    config: Option<&Path>,
    pipe: bool,
    inherit_all: bool,
    secret_profile: Option<&str>,
    request_id: Option<&str>,
    agent: Option<AgentTerminal<'_>>,
    cancelled: Option<&(dyn Fn() -> bool + Sync)>,
) -> Result<(
    String,
    std::os::unix::net::UnixStream,
    std::os::unix::net::UnixStream,
)> {
    use crate::interface::trace;
    let _admission = trace::span("terminal.admission");
    let from_mcp = request_id.is_some();
    let request_id = request_id.map_or_else(model::id, |id| Ok(id.into()))?;
    let owner_admit = trace::span("terminal.owner_admission");
    let mut environment = if inherit_all {
        shell_environment()?
    } else {
        let inputs = request(
            root,
            Action::CommandInputs {
                workspace: workspace.into(),
                named_command: None,
                config: config.map(Path::to_path_buf),
            },
            true,
        )?;
        inherited(&inputs["keys"])?
    };
    // An MCP server has no physical terminal from which to inherit TERM.
    if from_mcp {
        environment
            .entry("TERM".into())
            .or_insert_with(|| "xterm-256color".into());
    }
    // An enclosing process's legacy Shield preset must not reach the new agent.
    crate::features::agents::shield::strip_launch_environment(&mut environment);
    let admitted = super::manager::transport::begin_execution_cancellable(
        root,
        Action::AdHoc {
            input: model::AdHoc {
                codex_hook_review: agent.is_some_and(|agent| agent.codex_hook_review),
                agent_kind: agent.map(|agent| agent.kind.to_owned()),
                compose: None,
                workspace: workspace.into(),
                request_id: request_id.clone(),
                kind: if inherit_all { "shell" } else { "exec" }.into(),
                execution: binding.map(str::to_owned),
                argv: argv.to_vec(),
                cwd: cwd.map(str::to_owned),
                timeout_ms,
                environment,
                terminal: Some(crate::execution::process::model::Terminal { pipe, ..window() }),
                secret_profile: secret_profile.map(str::to_owned),
                config: config.map(Path::to_path_buf),
            },
        },
        None,
        cancelled,
    );
    let (admitted, owner) = match admitted {
        Ok(admitted) => admitted,
        Err(error) => {
            check_terminal_cancellation(cancelled)?;
            return Err(error);
        }
    };
    drop(owner_admit);
    #[cfg(target_os = "macos")]
    let failure = || {
        // A shell session reports its own outcome once it ends.
        agent?;
        let state = super::storage::Store::snapshot(root).ok()?;
        let execution = state.executions.executions.get(&request_id)?;
        agent_terminal::protocol_failure(&state, execution).or_else(|| {
            agent_terminal::stop_reason(execution)
                .map(|reason| crate::features::agents::relay::agent_stopped(&request_id, reason))
        })
    };
    #[cfg(not(target_os = "macos"))]
    let failure = || None;
    let opened = check_terminal_cancellation(cancelled).and_then(|()| {
        let field = |name: &str| {
            admitted[name]
                .as_str()
                .ok_or_else(|| Error::new("protocol_frame", format!("{name} missing")))
        };
        let (socket, token) = (field("terminal_socket")?, field("terminal_token")?);
        // The manager closes the owner channel once the execution ends.
        let starting = || owned::connected(&owner);
        let socket = Path::new(socket);
        connect_terminal(socket, token, &CONNECT, cancelled, starting, failure)
    });
    let stream = opened.map_err(|mut error| {
        // Dropping the owner records a lost client, so give the real reason first.
        match error.code.as_str() {
            "agent_execution_failed" | "agent_stopped" => {}
            "request_cancelled" => {
                end_execution(root, &request_id, "interrupt");
            }
            _ => {
                end_execution(root, &request_id, "terminal_unopened");
                error.context.insert("execution".into(), json!(request_id));
                error.context.insert(
                    "next".into(),
                    json!({"tool":"process_list", "arguments":{"workspace":workspace}}),
                );
            }
        }
        error
    })?;
    Ok((request_id, stream, owner))
}

/// How long an admitted command has to open its terminal socket. On a busy
/// machine a start can wait for a launch slot and retry its guard, so one that
/// hasn't ended gets longer.
struct Patience {
    /// Every start gets this long.
    least: Duration,
    /// A start whose execution hasn't ended gets this long.
    longest: Duration,
}

const CONNECT: Patience = Patience {
    least: Duration::from_secs(10),
    longest: Duration::from_mins(1),
};

/// The command was admitted, but its guard opened no terminal in time and
/// recorded no failure.
fn terminal_unopened(socket: &Path, waited: Duration, cause: &std::io::Error) -> Error {
    let mut error = Error::new(
        "terminal_unopened",
        format!(
            "Hub admitted the command but could not connect to its terminal at {} within {} seconds, so the command did not start: {cause}",
            socket.display(),
            waited.as_secs()
        ),
    );
    error.context.insert("path".into(), json!(socket));
    error
}

fn connect_terminal(
    socket: &Path,
    token: &str,
    patience: &Patience,
    cancelled: Option<&(dyn Fn() -> bool + Sync)>,
    starting: impl Fn() -> bool,
    failure: impl Fn() -> Option<Error>,
) -> Result<std::os::unix::net::UnixStream> {
    use crate::execution::process::terminal::{TOKEN, write_frame};
    use std::os::unix::net::UnixStream;
    let _connect = crate::interface::trace::span("terminal.connect");
    let started = Instant::now();
    let stream = loop {
        check_terminal_cancellation(cancelled)?;
        match UnixStream::connect(socket) {
            Ok(stream) => break stream,
            Err(error) => {
                let waited = started.elapsed();
                let overdue = waited >= patience.least;
                // The manager records an outcome before it ends the execution,
                // so this comes before looking for a recorded failure.
                let expired = waited >= patience.longest || overdue && !starting();
                if let Some(failure) = failure() {
                    return Err(failure);
                }
                if expired {
                    return Err(terminal_unopened(socket, waited, &error));
                }
                // Looking for a failure reads the saved state, so a slow start
                // is checked less often.
                let pause = if overdue { 200 } else { 20 };
                std::thread::sleep(Duration::from_millis(pause));
            }
        }
    };
    // The guard starts the command only after receiving this token.
    check_terminal_cancellation(cancelled)?;
    write_frame(&stream, TOKEN, token.as_bytes())
        .map_err(|error| failure().unwrap_or_else(|| error.into()))?;
    Ok(stream)
}

fn check_terminal_cancellation(cancelled: Option<&(dyn Fn() -> bool + Sync)>) -> Result<()> {
    if cancelled.is_some_and(|check| check()) {
        Err(Error::new(
            "request_cancelled",
            "terminal request was cancelled",
        ))
    } else {
        Ok(())
    }
}

#[cfg(test)]
mod terminal_admission_tests {
    use super::*;
    use crate::execution::process::terminal::read_frame;
    use std::os::unix::net::UnixListener;

    #[test]
    fn terminal_cancellation_after_connect_does_not_send_token() {
        let temp = tempfile::tempdir_in("/tmp").unwrap();
        let socket = temp.path().join("terminal");
        let listener = UnixListener::bind(&socket).unwrap();
        listener.set_nonblocking(true).unwrap();
        let cancel = AtomicBool::new(false);
        let cancelled = || cancel.swap(true, Ordering::SeqCst);

        let result = connect_terminal(
            &socket,
            "fixture-admission-token",
            &CONNECT,
            Some(&cancelled),
            || true,
            || None,
        );

        assert!(matches!(result, Err(error) if error.code == "request_cancelled"));
        let (peer, _) = listener.accept().unwrap();
        assert!(read_frame(&peer).unwrap().is_none());
    }

    #[test]
    fn a_start_still_under_way_outlasts_the_first_wait() {
        let temp = tempfile::tempdir_in("/tmp").unwrap();
        let socket = temp.path().join("terminal");
        let listener = std::cell::OnceCell::new();
        let patience = Patience {
            least: Duration::ZERO,
            longest: Duration::from_mins(1),
        };

        // The terminal opens only once the first wait is over.
        let stream = connect_terminal(
            &socket,
            "fixture-admission-token",
            &patience,
            None,
            || {
                listener.get_or_init(|| UnixListener::bind(&socket).unwrap());
                true
            },
            || None,
        )
        .unwrap();

        let (peer, _) = listener.get().unwrap().accept().unwrap();
        assert!(read_frame(&peer).unwrap().is_some());
        drop(stream);
    }

    #[test]
    fn a_start_that_ended_or_ran_out_of_time_is_reported() {
        let temp = tempfile::tempdir_in("/tmp").unwrap();
        let socket = temp.path().join("terminal");
        let minute = Duration::from_mins(1);
        let recorded = Error::new("agent_execution_failed", "fixture guard failed");
        for (longest, starting, failure, code) in [
            (minute, false, None, "terminal_unopened"),
            (Duration::ZERO, true, None, "terminal_unopened"),
            // A recorded failure explains more than the missing socket.
            (minute, false, Some(&recorded), "agent_execution_failed"),
        ] {
            let patience = Patience {
                least: Duration::ZERO,
                longest,
            };
            let error = connect_terminal(
                &socket,
                "fixture-admission-token",
                &patience,
                None,
                || starting,
                || failure.cloned(),
            )
            .unwrap_err();
            assert_eq!(error.code, code);
        }
    }

    #[test]
    fn an_unopened_terminal_names_its_socket() {
        let cause = std::io::Error::from_raw_os_error(2);
        let socket = Path::new("/acme/terminal.sock");
        let error = terminal_unopened(socket, Duration::from_secs(12), &cause);
        assert_eq!(error.code, "terminal_unopened");
        assert!(error.message.contains("/acme/terminal.sock"), "{error}");
        assert!(error.message.contains("within 12 seconds"), "{error}");
        assert!(error.message.contains("os error 2"), "{error}");
    }
}

/// Opens an owned command and relays this process's terminal to it.
///
/// Closing this client hangs up the command. In a PTY session, Ctrl+C reaches
/// the remote foreground job: as a byte in raw mode, or forwarded as one when
/// stdin is not a terminal. With `pipe`, an exec session keeps its literal
/// three streams while using the same guard.
#[expect(
    clippy::too_many_arguments,
    reason = "each argument is one independent terminal session option"
)]
pub(crate) fn attached(
    root: &Path,
    workspace: &str,
    argv: &[String],
    cwd: Option<&str>,
    timeout_ms: Option<u64>,
    binding: Option<&str>,
    config: Option<&Path>,
    inherit_all: bool,
    pipe: bool,
    secret_profile: Option<&str>,
) -> Result<(Value, u8)> {
    let raw = if pipe {
        RawMode(None)
    } else {
        RawMode::enter()
    };
    // Query the local terminal while admission proceeds. No child output is
    // relayed until capture finishes, so the reply still describes the parent.
    let admitting = crate::interface::trace::span("client.admission");
    let ((focus, pending_input, late), (request_id, stream, owner)) =
        std::thread::scope(|scope| -> Result<_> {
            let admission = scope.spawn(|| {
                admit_shell(
                    root,
                    workspace,
                    argv,
                    cwd,
                    timeout_ms,
                    binding,
                    config,
                    pipe,
                    inherit_all,
                    secret_profile,
                    None,
                    None,
                    None,
                )
            });
            let captured = focus::Mode::capture(raw.0.is_some());
            let admitted = admission
                .join()
                .map_err(|_| Error::new("shell_admission", "terminal admission worker failed"))??;
            Ok((captured?, admitted))
        })?;
    drop(admitting);
    let signals = relay::Signals::register()?;
    let signal_status = {
        let _relaying = crate::interface::trace::span("client.relay");
        relay::run(
            stream,
            &pending_input,
            (late, pipe),
            &signals,
            None,
            |reason| {
                request(
                    root,
                    Action::StopExecution {
                        execution: request_id.clone(),
                        reason: Some(reason.into()),
                    },
                    false,
                )
                .map(|_| ())
            },
        )?
    };
    drop(focus);
    drop(raw);
    let outcome = {
        let _waiting = crate::interface::trace::span("client.outcome");
        wait_session_result(root, &request_id, &signals, &owner)
    };
    let signal_status = signals.status().or(signal_status);
    match outcome {
        Ok(result) => {
            let status = signal_status.unwrap_or_else(|| exit_status(&result));
            Ok(completed(root, workspace, &result, status, Some(&signals)))
        }
        Err(_) if signal_status.is_some() => {
            let status = signal_status.expect("observed signal");
            Ok((
                json!({"operation":{"id":request_id},"exit_status":status}),
                status,
            ))
        }
        Err(error) => Err(error),
    }
}

fn wait_session_result(
    root: &Path,
    request_id: &str,
    signals: &relay::Signals,
    owner: &std::os::unix::net::UnixStream,
) -> Result<Value> {
    let deadline = Instant::now() + owned::OUTCOME_LIMIT;
    let mut owner_readable = false;
    loop {
        if signals.status().is_some() {
            return Err(Error::new(
                "command_interrupted",
                "client interrupted; manager owns cleanup",
            ));
        }
        match owned::observe(root, request_id, owner) {
            Ok(result) if terminal(&result) => return Ok(result),
            Ok(_) => {}
            Err(error) if error.code == "manager_handover" => {}
            Err(error) => return Err(error),
        }
        if Instant::now() >= deadline {
            return Err(Error::new(
                "cleanup_pending",
                format!(
                    "terminal ended; cleanup is still pending; inspect hub operation show {request_id}"
                ),
            ));
        }
        owned::wait_for_outcome(owner, Duration::from_millis(50), &mut owner_readable);
    }
}
fn completed(
    root: &Path,
    workspace: &str,
    result: &Value,
    status: u8,
    signals: Option<&relay::Signals>,
) -> (Value, u8) {
    if let Err(error) = finish_closure(root, result, &|| {
        signals.and_then(relay::Signals::status).is_some()
    }) {
        let _ = writeln!(
            std::io::stderr().lock(),
            "Hub closure wait failed: {error}; inspect hub workspace show -w {workspace}."
        );
    }
    let status = signals.and_then(relay::Signals::status).unwrap_or(status);
    (
        json!({"execution":result["execution"],"instances":result["instances"],"operation":result["operation"],"command":result["command"],"exit_status":status}),
        status,
    )
}

/// Waiting here is a convenience: the manager owns completion if this client dies.
fn finish_closure(root: &Path, execution: &Value, interrupted: &impl Fn() -> bool) -> Result<()> {
    let Some(workspace) = execution["execution"]["workspace_id"].as_str() else {
        return Ok(());
    };
    let mut close = execution["closure"].clone();
    if close["session_execution"] != execution["execution"]["id"]
        || !close["request_id"].is_string()
    {
        return Ok(());
    }
    let deadline = Instant::now() + Duration::from_secs(30);
    while !terminal(&close) && Instant::now() < deadline {
        if interrupted() {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(30));
        close = request(
            root,
            Action::Operation {
                operation: close["request_id"]
                    .as_str()
                    .expect("closure identity")
                    .into(),
            },
            false,
        )?;
    }
    if close["state"] == "succeeded" {
        let deleted: Vec<_> = ["checkout", "branches", "data"]
            .into_iter()
            .filter(|resource| {
                close["resources"][*resource] == "delete"
                    || (*resource == "checkout" && close["delete_checkout"] == true)
            })
            .collect();
        let _ = writeln!(
            std::io::stderr().lock(),
            "Hub removed the workspace; {}.",
            if deleted.is_empty() {
                "kept its checkout, branches and data".to_owned()
            } else {
                format!("deleted its {}", deleted.join(", "))
            }
        );
    } else {
        let _ = writeln!(
            std::io::stderr().lock(),
            "Hub closure {}: {}; inspect hub workspace show -w {workspace}.",
            close["state"],
            close["message"]
        );
    }
    Ok(())
}

#[cfg(test)]
mod closure_wait_tests;

/// Follows one private output stream until its generation or command ends, or Ctrl+C.
///
/// Human mode writes the raw bytes. JSON mode writes one NDJSON object per chunk,
/// with base64 bytes, a per-stream sequence and offsets, then an `end` object.
/// The manager never pushes: each chunk is one bounded request, so a slow reader
/// only delays itself.
pub(crate) fn follow(
    root: &Path,
    workspace: &str,
    service: Option<&str>,
    operation: Option<&str>,
    stream: &str,
    json: bool,
    page: (Option<&str>, Option<u64>, Option<u64>),
) -> Result<(Value, u8)> {
    follow_pages(
        workspace,
        json,
        page.0,
        Duration::from_millis(100),
        |cursor| {
            request(
                root,
                Action::LogPage {
                    workspace: workspace.into(),
                    operation: operation.map(Into::into),
                    service: service.map(Into::into),
                    stream: stream.into(),
                    cursor: cursor.map(str::to_owned),
                    limit: page.1,
                    tail: page.2,
                },
                false,
            )
        },
    )
}

/// Shared signal, NDJSON and output lifetime for retained and container log pages.
pub(crate) fn follow_pages(
    workspace: &str,
    json: bool,
    initial_cursor: Option<&str>,
    idle: Duration,
    mut read: impl FnMut(Option<&str>) -> Result<Value>,
) -> Result<(Value, u8)> {
    let interrupted = Arc::new(AtomicBool::new(false));
    let _signal = LogInterrupt(signal_hook::flag::register(
        signal_hook::consts::SIGINT,
        Arc::clone(&interrupted),
    )?);
    let mut cursor = initial_cursor.map(str::to_owned);
    let mut sequence = 0u64;
    let mut out = std::io::stdout();
    let reason = loop {
        if interrupted.load(Ordering::SeqCst) {
            break "interrupted";
        }
        let chunk = read(cursor.as_deref())?;
        let encoded = chunk["bytes"].as_str().unwrap_or_default();
        let written = if json {
            if encoded.is_empty() && chunk["running"] == true {
                Ok(())
            } else {
                sequence += 1;
                writeln!(
                    out,
                    "{}",
                    json!({"version":1,"sequence":sequence,"workspace":workspace,"data":chunk})
                )
            }
        } else {
            out.write_all(&decode_output(encoded)?)
        };
        if written.and_then(|()| out.flush()).is_err() {
            break "closed";
        }
        let next = chunk["next_cursor"].as_str().map(str::to_owned);
        if next.is_none() {
            break "finished";
        }
        if encoded.is_empty() {
            std::thread::sleep(idle);
        }
        cursor = next;
    };
    if json && reason != "closed" {
        sequence += 1;
        let _ = writeln!(
            out,
            "{}",
            json!({"version":1,"sequence":sequence,"workspace":workspace,"event":"end","reason":reason})
        );
    }
    Ok((json!({"streamed":true}), 0))
}

struct LogInterrupt(signal_hook::SigId);
impl Drop for LogInterrupt {
    fn drop(&mut self) {
        signal_hook::low_level::unregister(self.0);
    }
}

fn terminal(result: &Value) -> bool {
    let key = if result["execution"].is_object() {
        "execution"
    } else {
        "operation"
    };
    terminal_phase(&result[key])
}

fn terminal_phase(record: &Value) -> bool {
    matches!(
        record["phase"].as_str(),
        Some("succeeded" | "failed" | "cancelled" | "recovery_required")
    )
}
