//! The private relay process for a terminal started by the one-shot CLI.

use super::{CLOSED_GRACE, Error, Launch, Result, Start, Terminal, relay_operator, replay};
use canonic_supervisor_kit::frame;
use nix::poll::{PollFd, PollFlags, PollTimeout, poll};
use serde_json::Value;
use std::{
    io,
    os::fd::{AsFd, OwnedFd},
    os::unix::{
        net::{UnixListener, UnixStream},
        process::CommandExt,
    },
    path::Path,
    process::{Command, Stdio},
    thread,
    time::Instant,
};

/// Answers clients of a closed terminal for `CLOSED_GRACE`: followers
/// reading its last milestones and the first CLI attachment draining its
/// output. Ordinary reattachment and replay are refused after exit.
pub(super) fn serve_completed(terminal: &Terminal, listener: &UnixListener) {
    let deadline = Instant::now() + CLOSED_GRACE;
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
                if canonic_supervisor_kit::endpoint::check_peer(&stream).is_ok() {
                    let _ = relay_operator(terminal, stream, None);
                }
            }
            Err(error) if super::accept_retryable(&error) => {}
            Err(_) => break,
        }
    }
}

pub(crate) fn supported(kind: &str) -> bool {
    crate::features::agents::adapter(kind)
        .is_ok_and(crate::features::agents::AgentAdapter::supports_detached_terminal)
}

/// Send the prompt over a private inherited socket. The child keeps the
/// existing foreground execution owner channel and relays the terminal.
#[allow(
    unsafe_code,
    reason = "the child uses only the async-signal-safe setsid syscall"
)]
pub(crate) fn start(root: &Path, input: &Start) -> Result<Value> {
    // Reject invalid prompt files before their JSON encoding reaches the frame limit.
    crate::features::agents::capabilities::validate(
        input.model.as_deref(),
        input.prompt.as_deref(),
    )?;
    let (mut client, child) = UnixStream::pair()?;
    let executable = std::env::current_exe()?;
    let mut command = Command::new(&executable);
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
    let mut child = command
        .spawn()
        .map_err(|cause| Error::io("start the agent terminal with", &executable, &cause))?;
    thread::Builder::new().spawn(move || {
        let _ = child.wait();
    })?;
    frame::write_json(&mut client, input, frame::DEFAULT_LIMIT)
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
        Ok((session, operator)) => {
            send(
                &mut client,
                &Ok(launch.result(session.terminal.permission_mode.as_ref())),
            )?;
            drop(client);
            operator.serve(Some(&launch.digest));
            Ok(())
        }
        Err(error) if error.code == "terminal_occupied" => send(
            &mut client,
            &replay(&launch.path, &launch.digest).map(|()| launch.replayed_result()),
        ),
        Err(error) => send(&mut client, &Err(error)),
    }
}

fn send(client: &mut UnixStream, reply: &Result<Value>) -> Result<()> {
    frame::write_json(client, reply, frame::DEFAULT_LIMIT).map_err(|error| protocol(&error))
}

fn protocol(error: &canonic_supervisor_kit::Error) -> Error {
    Error::new("terminal_owner", error.to_string())
}
