//! The private relay process for a terminal started by the one-shot CLI.

use super::{ATTACHED, Error, Launch, Result, Start, Terminal, owned, relay_operator, replay};
use crate::execution::process::terminal::{DATA, read_frame, write_frame};
use canonic_process_kit::frame;
use nix::poll::{PollFd, PollFlags, PollTimeout, poll};
use serde_json::Value;
use std::{
    io::{self, Write},
    os::fd::{AsFd, OwnedFd},
    os::unix::{
        net::{UnixListener, UnixStream},
        process::CommandExt,
    },
    path::Path,
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};

pub(super) const COMPLETED_TURN_WAIT: Duration = Duration::from_secs(30);
const COMPLETED_TRANSCRIPT: [u8; 1] = [1];

/// Answers clients of a closed terminal for `wait`: followers reading its
/// last milestones and, with the launch `digest`, its completed transcript.
pub(super) fn serve_completed(
    terminal: &Terminal,
    listener: &UnixListener,
    digest: Option<&str>,
    wait: Duration,
) {
    let deadline = Instant::now() + wait;
    let mut watched = [PollFd::new(listener.as_fd(), PollFlags::POLLIN)];
    while let Some(remaining) = deadline.checked_duration_since(Instant::now()) {
        let timeout = PollTimeout::try_from(remaining).unwrap_or(PollTimeout::MAX);
        match poll(&mut watched, timeout) {
            Ok(0) => break,
            Ok(_) => {}
            Err(nix::errno::Errno::EINTR) => continue,
            Err(_) => break,
        }
        match listener.accept() {
            Ok((stream, _)) => {
                if canonic_process_kit::endpoint::check_peer(&stream).is_ok() {
                    let _ = relay_operator(terminal, stream, digest);
                }
            }
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {}
            Err(_) => break,
        }
    }
}

pub(super) fn send_transcript(stream: &UnixStream, output: &[u8]) -> Result<()> {
    write_frame(stream, ATTACHED, &COMPLETED_TRANSCRIPT)?;
    write_frame(stream, DATA, output).map_err(Into::into)
}

pub(super) fn read_transcript(
    root: &Path,
    id: &str,
    stream: &UnixStream,
    payload: &[u8],
) -> Result<Option<u8>> {
    if payload != COMPLETED_TRANSCRIPT {
        return Ok(None);
    }
    let Some((DATA, output)) = read_frame(stream)? else {
        return Err(Error::new(
            "terminal_attach",
            "the completed transcript is unavailable",
        ));
    };
    io::stdout().lock().write_all(&output)?;
    Ok(Some(super::super::exit_status(&owned::execution(
        root, id,
    )?)))
}

pub(crate) fn supported(kind: &str) -> bool {
    matches!(kind, "claude" | "codex")
}

/// Send the prompt over a private inherited socket. The child keeps the
/// existing foreground execution owner channel and relays the terminal.
#[allow(
    unsafe_code,
    reason = "the child uses only the async-signal-safe setsid syscall"
)]
pub(crate) fn start(root: &Path, mut input: Start) -> Result<Value> {
    // Reject invalid prompt files before their JSON encoding reaches the frame limit.
    crate::features::agents::capabilities::validate(
        input.model.as_deref(),
        input.prompt.as_deref(),
    )?;
    if let Some(mode) = &input.shield_mode {
        let state = super::storage::Store::snapshot(root)?;
        let workspace = state.workspaces.get(&input.workspace).ok_or_else(|| {
            Error::new(
                "workspace_missing",
                "the selected workspace is no longer registered",
            )
        })?;
        let (_, token) = crate::features::agents::shield::launch_token(
            &input.kind,
            mode,
            &workspace.checkout.path,
            true,
        )?;
        input.shield_token = Some(token);
    }
    let (mut client, child) = UnixStream::pair()?;
    let mut command = Command::new(std::env::current_exe()?);
    command
        .arg("agent-terminal-owner")
        .arg(root)
        .stdin(Stdio::from(OwnedFd::from(child)))
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    // SAFETY: setsid creates a new session without accessing any Rust state.
    unsafe {
        command.pre_exec(|| nix::unistd::setsid().map(|_| ()).map_err(io::Error::from));
    }
    let mut child = command.spawn()?;
    thread::Builder::new().spawn(move || {
        let _ = child.wait();
    })?;
    frame::write_json(&mut client, &input, frame::DEFAULT_LIMIT)
        .map_err(|error| protocol(&error))?;
    frame::read_json::<Result<Value>>(&mut client, frame::DEFAULT_LIMIT)
        .map_err(|error| protocol(&error))?
}

pub(crate) fn serve(root: &Path) -> Result<()> {
    // Keep the inherited duplex socket private, even from launch subprocesses.
    let socket = canonic_mcp_kit::stdio::protect()?.input;
    let mut client = UnixStream::from(OwnedFd::from(socket));
    let input: Start =
        frame::read_json(&mut client, frame::DEFAULT_LIMIT).map_err(|error| protocol(&error))?;
    if !supported(&input.kind) {
        return send(
            &mut client,
            &Err(Error::new(
                "invocation",
                "unsupported detached terminal kind",
            )),
        );
    }
    let launch = match Launch::new(root, &input) {
        Ok(launch) => launch,
        Err(error) => return send(&mut client, &Err(error)),
    };
    // Only one frame comes from the launching CLI. Further readability
    // indicates EOF or unexpected input, either of which cancels admission.
    let cancelled = || {
        let mut watched = [PollFd::new(client.as_fd(), PollFlags::POLLIN)];
        poll(&mut watched, PollTimeout::ZERO).is_ok_and(|count| count > 0)
    };
    match launch.open(cancelled) {
        Ok((_session, operator)) => {
            send(&mut client, &Ok(launch.result()))?;
            drop(client);
            operator.serve(Some(&launch.digest));
            Ok(())
        }
        Err(error) if error.code == "terminal_occupied" => send(
            &mut client,
            &replay(&launch.path, &launch.digest).map(|()| launch.result()),
        ),
        Err(error) => send(&mut client, &Err(error)),
    }
}

fn send(client: &mut UnixStream, reply: &Result<Value>) -> Result<()> {
    frame::write_json(client, reply, frame::DEFAULT_LIMIT).map_err(|error| protocol(&error))
}

fn protocol(error: &canonic_process_kit::Error) -> Error {
    Error::new("terminal_owner", error.to_string())
}

#[cfg(test)]
mod tests {
    use super::super::{ATTACH, HANDSHAKE_TIMEOUT, Listener, State};
    use super::*;
    use std::sync::Mutex;

    #[test]
    fn detached_claude_turn_can_be_read_after_exit() {
        let temp = tempfile::tempdir_in("/tmp").unwrap();
        let path = temp.path().join("terminal");
        let listener = Listener::bind(path.clone()).unwrap();
        let (stream, _peer) = UnixStream::pair().unwrap();
        let terminal = Terminal {
            state: Mutex::new(State {
                closed: true,
                output: b"completed answer".to_vec(),
                ..State::default()
            }),
            stream,
            output_scope: crate::features::pagination::scope("agent_terminal_read", &"turn")
                .unwrap(),
            workspace: String::new(),
            kind: "claude".into(),
            one_turn: true,
            structured: true,
        };
        thread::scope(|scope| {
            scope.spawn(|| {
                serve_completed(
                    &terminal,
                    &listener.socket,
                    Some("request"),
                    HANDSHAKE_TIMEOUT,
                );
            });
            replay(&path, "request").unwrap();
            let client = UnixStream::connect(&path).unwrap();
            client.set_read_timeout(Some(HANDSHAKE_TIMEOUT)).unwrap();
            write_frame(&client, ATTACH, &[]).unwrap();
            assert_eq!(
                read_frame(&client).unwrap(),
                Some((ATTACHED, COMPLETED_TRANSCRIPT.to_vec()))
            );
            assert_eq!(
                read_frame(&client).unwrap(),
                Some((DATA, b"completed answer".to_vec()))
            );
        });
    }
}
