//! Foreground executions owned by an in-process client and bounded output tails.
//!
//! The MCP server holds these owners instead of a terminal: dropping an
//! [`Owned`] closes its channel, and the manager stops the execution as it
//! does when a foreground terminal disconnects.

use super::{Action, Result, Value, decode_output, request, targets};
use std::{collections::BTreeMap, os::unix::net::UnixStream, path::Path, time::Duration};

/// The largest output tail returned, in bytes.
pub(crate) const MAX_TAIL: u64 = 256 * 1024;
/// One bounded preparation and activation window, then ordinary cleanup.
pub(super) const OUTCOME_LIMIT: Duration = Duration::from_secs(100);

/// A foreground execution this process owns until the value is dropped.
pub(crate) struct Owned {
    execution: String,
    channel: UnixStream,
}

impl Owned {
    /// The owned execution's ID.
    pub(crate) fn execution(&self) -> &str {
        &self.execution
    }

    pub(crate) fn observe(&self, root: &Path) -> Result<Value> {
        observe(root, &self.execution, &self.channel)
    }

    pub(crate) fn connected(&self) -> bool {
        connected(&self.channel)
    }
}

pub(super) fn connected(channel: &UnixStream) -> bool {
    use nix::{
        errno::Errno,
        sys::socket::{MsgFlags, recv},
    };
    use std::os::fd::AsRawFd;
    matches!(
        recv(
            channel.as_raw_fd(),
            &mut [0],
            MsgFlags::MSG_PEEK | MsgFlags::MSG_DONTWAIT
        ),
        Ok(1..) | Err(Errno::EAGAIN | Errno::EINTR)
    )
}

/// Polls for a durable outcome. Once the owner channel becomes readable by
/// data or its end, it stays readable, so subsequent waits use the interval.
pub(super) fn wait_for_outcome(channel: &UnixStream, interval: Duration, readable: &mut bool) {
    use nix::poll::{PollFd, PollFlags, PollTimeout, poll};
    use std::os::fd::AsFd;
    if *readable {
        std::thread::sleep(interval);
        return;
    }
    let mut fds = [PollFd::new(channel.as_fd(), PollFlags::POLLIN)];
    let timeout = PollTimeout::try_from(interval).unwrap_or(PollTimeout::ZERO);
    *readable = if let Ok(ready) = poll(&mut fds, timeout) {
        ready > 0
    } else {
        std::thread::sleep(interval);
        false
    };
    crate::interface::trace::count(
        if *readable {
            "outcome.owner_wakes"
        } else {
            "outcome.interval_wakes"
        },
        1,
    );
}

/// An offline projection is not a committed outcome while the exact admitting
/// channel remains held by a predecessor or standby successor. Retry only this
/// read; never resend an uncertain admission or infer cancellation from a pause.
pub(crate) fn pending_projection(result: &Value) -> bool {
    result["live"] == false
        && matches!(
            result["execution"]["saved_phase"].as_str(),
            Some("accepted" | "planning" | "waiting" | "running" | "stopping")
        )
}

pub(crate) fn observe(root: &Path, execution_id: &str, channel: &UnixStream) -> Result<Value> {
    let result = match execution(root, execution_id) {
        Ok(result) => result,
        Err(error)
            if matches!(
                error.code.as_str(),
                "manager_unavailable"
                    | "manager_draining"
                    | "manager_capacity"
                    | "io_error"
                    | "protocol_frame"
                    | "manager_timeout"
                    | "manager_protocol"
            ) && connected(channel) =>
        {
            return Err(super::Error::new(
                "manager_handover",
                "the connected owner is waiting for a fresh execution observation",
            ));
        }
        Err(error) => return Err(error),
    };
    if pending_projection(&result) && connected(channel) {
        return Err(super::Error::new(
            "manager_handover",
            "the owner remains connected while its coordinator is unavailable",
        ));
    }
    Ok(result)
}

/// Admits a foreground target run owned by the returned value.
#[expect(
    clippy::too_many_arguments,
    reason = "Each argument is one independent run option"
)]
pub(crate) fn run(
    root: &Path,
    workspace: &str,
    names: &[String],
    request_id: Option<&str>,
    show_private: bool,
    overrides: &BTreeMap<String, String>,
    config: Option<&Path>,
    image: Option<crate::workspaces::ManagerImage<'_>>,
) -> Result<(Value, Owned)> {
    let (execution, action) = targets::run_action(
        root,
        workspace,
        names,
        request_id,
        false,
        show_private,
        overrides,
        config,
        image,
        None,
    )?;
    let (result, channel) =
        super::super::manager::transport::begin_execution_with(root, action, image)?;
    Ok((result, Owned { execution, channel }))
}

/// Admits a detached target run; the manager owns it.
#[expect(
    clippy::too_many_arguments,
    reason = "Each argument is one independent run option"
)]
pub(crate) fn detach(
    root: &Path,
    workspace: &str,
    names: &[String],
    request_id: Option<&str>,
    show_private: bool,
    overrides: &BTreeMap<String, String>,
    config: Option<&Path>,
    image: Option<crate::workspaces::ManagerImage<'_>>,
) -> Result<Value> {
    let (_, action) = targets::run_action(
        root,
        workspace,
        names,
        request_id,
        true,
        show_private,
        overrides,
        config,
        image,
        None,
    )?;
    super::super::manager::transport::request_for_run(root, action, image)
}

/// Admits one exact command owned by the returned value.
#[expect(
    clippy::too_many_arguments,
    reason = "Each argument is one independent exec option"
)]
pub(crate) fn exec<'a>(
    root: &'a Path,
    workspace: &str,
    argv: &[String],
    cwd: Option<&str>,
    timeout_ms: Option<u64>,
    request_id: Option<&str>,
    binding: Option<&str>,
    config: Option<&Path>,
    compose: Option<&crate::execution::compose::MemberRequest>,
) -> Result<(Value, Owned, TailReader<'a>)> {
    let (execution, action) = targets::ad_hoc_action(
        root, workspace, argv, cwd, timeout_ms, request_id, binding, config, compose,
    )?;
    let (result, channel) = super::super::manager::transport::begin_execution(root, action)?;
    Ok((result, Owned { execution, channel }, TailReader::new(root)))
}

/// The current state of one execution, without launching a manager.
pub(crate) fn execution(root: &Path, id: &str) -> Result<Value> {
    request(
        root,
        Action::Execution {
            execution: id.to_owned(),
        },
        false,
    )
}

/// The CLI exit status of a finished execution.
pub(crate) fn exit_status(result: &Value) -> u8 {
    targets::exit_status(result)
}

/// Adds output only to the initiating client's response, never to its receipt.
pub(crate) fn add_run_output(root: &Path, workspace: &str, result: &mut Value, private: bool) {
    const LIMIT: usize = 4 * 1024 * 1024;
    if !private {
        return;
    }
    let Some(diagnostic) = result.get_mut("failure_diagnostic") else {
        return;
    };
    let Some(operation) = diagnostic["operation_id"].as_str().map(str::to_owned) else {
        return;
    };
    let read = |stream: &str, offset| {
        let chunk = request(
            root,
            Action::Read {
                workspace: workspace.into(),
                operation: Some(operation.clone()),
                service: None,
                stream: stream.into(),
                offset,
            },
            false,
        )?;
        let bytes = decode_output(chunk["bytes"].as_str().unwrap_or_default())?;
        Ok::<_, super::Error>((bytes, chunk["size"].as_u64().unwrap_or_default()))
    };
    for stream in ["stdout", "stderr"] {
        let mut output = Vec::new();
        while let Ok((bytes, size)) = read(stream, output.len() as u64) {
            if bytes.is_empty() {
                break;
            }
            let truncated = size > LIMIT as u64;
            output.extend(bytes.into_iter().take(LIMIT - output.len()));
            if output.len() as u64 >= size || output.len() == LIMIT {
                if size > 0 {
                    diagnostic["private_output"][stream] = serde_json::json!({
                        "text":String::from_utf8_lossy(&output),"truncated":truncated
                    });
                }
                break;
            }
        }
    }
}

/// Bounded output reads for one project; reading starts no manager.
pub(crate) struct TailReader<'a> {
    root: &'a Path,
}

impl<'a> TailReader<'a> {
    pub(crate) fn new(root: &'a Path) -> Self {
        Self { root }
    }

    /// Return only the requested final bytes, preserving binary output.
    pub(crate) fn tail(
        &self,
        workspace: &str,
        service: Option<&str>,
        operation: Option<&str>,
        stream: &str,
        limit: u64,
    ) -> Result<(Vec<u8>, bool)> {
        let limit = limit.min(MAX_TAIL);
        let result = request(
            self.root,
            Action::ReadTail {
                workspace: workspace.into(),
                operation: operation.map(Into::into),
                service: service.map(Into::into),
                stream: stream.into(),
                limit,
            },
            false,
        )?;
        let mut bytes = decode_output(result["bytes"].as_str().unwrap_or_default())?;
        bytes.truncate(usize::try_from(limit).unwrap_or(usize::MAX));
        Ok((bytes, result["truncated"].as_bool().unwrap_or(false)))
    }
}
