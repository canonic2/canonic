//! Bounded newline JSON transport for child processes and host proxies.

use super::model::{HostInfo, Observation};
use crate::workspaces::{Error, Result};
use serde_json::{Value, json};
#[cfg(unix)]
use std::{
    io::{BufRead, BufReader, Read, Write},
    path::Path,
    process::{Child, ChildStdin, Command, Stdio},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::{Receiver, RecvTimeoutError, SyncSender, sync_channel},
    },
    thread::JoinHandle,
    time::{Duration, Instant},
};

#[cfg(unix)]
const RPC_TIMEOUT: Duration = Duration::from_secs(10);
#[cfg(unix)]
const PROBE_POLL_MS: u16 = 50;

#[cfg_attr(
    not(unix),
    expect(dead_code, reason = "only Unix host backends read requests")
)]
pub(crate) enum Request {
    Inspect {
        thread_id: String,
    },
    LookupTurn {
        thread_id: String,
        turn_id: String,
    },
    Start {
        workspace: std::path::PathBuf,
        context: String,
        model: Option<String>,
    },
    Send {
        thread_id: String,
        prompt: String,
        model: Option<String>,
        turn_id: Option<String>,
    },
    Archive {
        thread_id: String,
    },
}

#[cfg_attr(
    not(unix),
    expect(dead_code, reason = "only Unix host backends produce these replies")
)]
pub(crate) enum Reply {
    TurnFound {
        thread_id: String,
        turn_id: String,
        found: bool,
    },
    Observation(Observation),
    Turn {
        thread_id: String,
        turn_id: String,
        delivery: String,
    },
    Archived,
}

/// The real protocol adapter and deterministic peers share this I/O boundary.
/// Errors after possible transmission are uncertain unless this boundary
/// supplies evidence of no send or a correlated explicit rejection.
pub(crate) trait Backend {
    fn info(&self) -> &HostInfo;
    fn request(&mut self, request: Request) -> Result<Reply>;
    /// A read-only host preview of every thread an archive would affect.
    /// Adapters without evidence of the cascade must refuse before any effect.
    fn archive_preview(&mut self, _: &str) -> Result<Vec<String>> {
        Err(Error::new(
            "agent_capability",
            "this adapter cannot preview archive effects; use the host UI",
        ))
    }
}

/// Only the request boundary can establish that an effect was not performed.
#[derive(Clone, Copy, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum FailureEvidence {
    NotSent,
    #[cfg(unix)]
    Rejected,
}

pub(crate) fn definite_failure(mut error: Error, evidence: FailureEvidence) -> Error {
    error
        .context
        .insert("host_request_outcome".into(), json!(evidence));
    error
}

pub(crate) fn is_definite_failure(error: &Error) -> bool {
    matches!(
        error
            .context
            .get("host_request_outcome")
            .and_then(Value::as_str),
        Some("not_sent" | "rejected")
    )
}

/// The caller owns future sends, not work the host already acknowledged.
pub(crate) struct Owned<'a> {
    pub(crate) backend: &'a mut dyn Backend,
    pub(crate) connected: &'a dyn Fn() -> bool,
}

impl Backend for Owned<'_> {
    fn info(&self) -> &HostInfo {
        self.backend.info()
    }
    fn request(&mut self, request: Request) -> Result<Reply> {
        if !(self.connected)() {
            return Err(definite_failure(
                Error::new(
                    "agent_cancelled",
                    "caller disconnected before the next host request",
                ),
                FailureEvidence::NotSent,
            ));
        }
        self.backend.request(request)
    }
    fn archive_preview(&mut self, thread: &str) -> Result<Vec<String>> {
        if !(self.connected)() {
            return Err(Error::new(
                "agent_cancelled",
                "caller disconnected before archive preview",
            ));
        }
        self.backend.archive_preview(thread)
    }
}

#[cfg(unix)]
pub(crate) struct Proxy {
    child: Child,
    input: Option<ChildStdin>,
    output: Option<Receiver<Result<Value>>>,
    reader: Option<JoinHandle<()>>,
    sequence: u64,
    probe_stopped: Option<Arc<AtomicBool>>,
}

#[cfg(unix)]
impl Proxy {
    pub(crate) fn codex(socket: &Path) -> Result<Self> {
        use std::os::unix::fs::{FileTypeExt, MetadataExt};
        let metadata = std::fs::symlink_metadata(socket)?;
        if !metadata.file_type().is_socket() || metadata.uid() != nix::unistd::getuid().as_raw() {
            return Err(Error::new(
                "agent_unavailable",
                "select an existing current-user Codex control socket",
            ));
        }
        let mut command = Command::new("codex");
        command.args(["app-server", "proxy", "--sock"]).arg(socket);
        Self::spawn(&mut command)
    }

    pub(super) fn spawn(command: &mut Command) -> Result<Self> {
        Self::spawn_child(command, false)
    }

    #[cfg(target_os = "macos")]
    pub(crate) fn spawn_probe(command: &mut Command) -> Result<Self> {
        use std::os::unix::process::CommandExt;

        // The CLI launcher can delegate to a native process that inherits the
        // reply pipe. Give the probe its own group so dropping it ends both.
        Self::spawn_child(command.process_group(0), true)
    }

    fn spawn_child(command: &mut Command, probe: bool) -> Result<Self> {
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|_| {
                Error::new(
                    "agent_unavailable",
                    "cannot start the Codex app-server process; check the installed CLI",
                )
            })?;
        let input = child.stdin.take();
        if let Some(input) = &input
            && nix::fcntl::fcntl(
                input,
                nix::fcntl::FcntlArg::F_SETFL(nix::fcntl::OFlag::O_NONBLOCK),
            )
            .is_err()
        {
            stop_child(&mut child, probe);
            return Err(Error::new(
                "agent_unavailable",
                "cannot configure bounded proxy input",
            ));
        }
        let stdout = child.stdout.take().expect("piped protocol output");
        let (sender, receiver) = sync_channel(32);
        let probe_stopped = probe.then(|| Arc::new(AtomicBool::new(false)));
        #[cfg(target_os = "macos")]
        let stopped = probe_stopped.clone();
        let reader = std::thread::spawn(move || {
            #[cfg(target_os = "macos")]
            if let Some(stopped) = stopped {
                read_frames(ProbeOutput { stdout, stopped }, &sender);
                return;
            }
            read_frames(stdout, &sender);
        });
        Ok(Self {
            child,
            input,
            output: Some(receiver),
            reader: Some(reader),
            sequence: 0,
            probe_stopped,
        })
    }

    pub(crate) fn notify(&mut self, method: &str, params: Value) -> Result<()> {
        self.notify_until(method, params, Instant::now() + RPC_TIMEOUT, None)
    }

    #[cfg(target_os = "macos")]
    pub(crate) fn notify_probe(
        &mut self,
        method: &str,
        params: Value,
        deadline: Instant,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<()> {
        self.notify_until(method, params, deadline, Some(cancelled))
    }

    fn notify_until(
        &mut self,
        method: &str,
        params: Value,
        deadline: Instant,
        cancelled: Option<&dyn Fn() -> bool>,
    ) -> Result<()> {
        let mut frame = json!({"method":method});
        frame["params"] = params;
        self.write_until(&frame, deadline, cancelled)
    }

    fn write_until(
        &mut self,
        value: &Value,
        deadline: Instant,
        cancelled: Option<&dyn Fn() -> bool>,
    ) -> Result<()> {
        let mut bytes = serde_json::to_vec(value)?;
        if bytes.len() > 1024 * 1024 {
            return Err(Error::new("invocation", "host request exceeds 1 MiB"));
        }
        let input = self
            .input
            .as_mut()
            .ok_or_else(|| Error::new("agent_unavailable", "host connection is closed"))?;
        bytes.push(b'\n');
        let mut written = 0;
        while written < bytes.len() {
            check_cancelled(cancelled)?;
            let remaining = deadline
                .checked_duration_since(Instant::now())
                .ok_or_else(|| {
                    Error::new(
                        "agent_outcome_unknown",
                        "host request transmission deadline elapsed",
                    )
                })?;
            match input.write(&bytes[written..]) {
                Ok(0) => {
                    return Err(Error::new(
                        "agent_outcome_unknown",
                        "host closed its protocol input",
                    ));
                }
                Ok(count) => written += count,
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    use std::os::fd::AsFd;
                    let mut fds = [nix::poll::PollFd::new(
                        input.as_fd(),
                        nix::poll::PollFlags::POLLOUT,
                    )];
                    let poll_ms = if cancelled.is_some() {
                        PROBE_POLL_MS
                    } else {
                        100
                    };
                    let wait = u16::try_from(remaining.as_millis()).unwrap_or(poll_ms);
                    nix::poll::poll(&mut fds, wait.min(poll_ms)).map_err(|_| {
                        Error::new("agent_outcome_unknown", "host input readiness failed")
                    })?;
                }
                Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
                Err(error) => return Err(error.into()),
            }
        }
        Ok(())
    }

    pub(crate) fn call(&mut self, method: &str, params: Value) -> Result<Value> {
        self.call_until(method, params, Instant::now() + RPC_TIMEOUT, None)
    }

    #[cfg(target_os = "macos")]
    pub(crate) fn call_probe(
        &mut self,
        method: &str,
        params: Value,
        deadline: Instant,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<Value> {
        self.call_until(method, params, deadline, Some(cancelled))
    }

    fn call_until(
        &mut self,
        method: &str,
        params: Value,
        deadline: Instant,
        cancelled: Option<&dyn Fn() -> bool>,
    ) -> Result<Value> {
        self.sequence += 1;
        let id = self.sequence;
        let mut frame = json!({"id":id,"method":method});
        frame["params"] = params;
        self.write_until(&frame, deadline, cancelled)
            .map_err(|error| {
                if error.code == "request_cancelled" {
                    error
                } else {
                    Error::new(
                        "agent_outcome_unknown",
                        "host connection failed during request transmission",
                    )
                }
            })?;
        loop {
            check_cancelled(cancelled)?;
            let remaining = deadline
                .checked_duration_since(Instant::now())
                .ok_or_else(|| {
                    Error::new(
                        "agent_outcome_unknown",
                        "host reply deadline elapsed; inspect the operation before retrying",
                    )
                })?;
            let wait = if cancelled.is_some() {
                remaining.min(Duration::from_millis(u64::from(PROBE_POLL_MS)))
            } else {
                remaining
            };
            let value = match self
                .output
                .as_ref()
                .expect("connected proxy")
                .recv_timeout(wait)
            {
                Ok(value) => value?,
                Err(RecvTimeoutError::Timeout) if cancelled.is_some() => continue,
                Err(_) => {
                    return Err(Error::new(
                        "agent_outcome_unknown",
                        "host reply was lost; inspect the operation before retrying",
                    ));
                }
            };
            if value["method"].is_string() {
                // A notification is skipped; a host request needs its own UI.
                if value.get("id").is_some() {
                    return Err(Error::new(
                        "agent_refused",
                        "the host requires an interactive request; continue in its own UI",
                    ));
                }
                continue;
            }
            if value["id"] != id {
                continue;
            }
            if let Some(error) = value.get("error") {
                let Some(code) = error["code"]
                    .as_i64()
                    .filter(|_| error["message"].is_string())
                else {
                    return Err(Error::new(
                        "agent_unavailable",
                        "host returned a malformed error reply",
                    ));
                };
                return Err(definite_failure(
                    Error::new(
                        if code == -32601 {
                            "agent_capability"
                        } else {
                            "agent_refused"
                        },
                        format!(
                            "host refused {method} (protocol code {code}); host details were not retained"
                        ),
                    ),
                    FailureEvidence::Rejected,
                ));
            }
            return value
                .get("result")
                .cloned()
                .ok_or_else(|| Error::new("agent_unavailable", "host reply omitted its result"));
        }
    }
}

#[cfg(unix)]
fn check_cancelled(cancelled: Option<&dyn Fn() -> bool>) -> Result<()> {
    if cancelled.is_some_and(|cancelled| cancelled()) {
        return Err(Error::new(
            "request_cancelled",
            "Codex hook inventory was cancelled",
        ));
    }
    Ok(())
}

#[cfg(unix)]
fn read_frames(output: impl Read, sender: &SyncSender<Result<Value>>) {
    let mut reader = BufReader::new(output);
    loop {
        let mut bytes = Vec::new();
        match reader
            .by_ref()
            .take(1024 * 1024 + 1)
            .read_until(b'\n', &mut bytes)
        {
            Ok(0) => break,
            Ok(_) => {
                let value = if bytes.len() > 1024 * 1024 {
                    Err(Error::new("agent_unavailable", "host frame exceeds 1 MiB"))
                } else {
                    serde_json::from_slice(&bytes).map_err(|_| {
                        Error::new("agent_unavailable", "host returned invalid protocol JSON")
                    })
                };
                let failed = value.is_err();
                if sender.send(value).is_err() || failed {
                    break;
                }
            }
            Err(_) => {
                let _ = sender.send(Err(Error::new(
                    "agent_unavailable",
                    "host protocol output closed",
                )));
                break;
            }
        }
    }
}

#[cfg(target_os = "macos")]
struct ProbeOutput {
    stdout: std::process::ChildStdout,
    stopped: Arc<AtomicBool>,
}

#[cfg(target_os = "macos")]
impl Read for ProbeOutput {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        use nix::{
            errno::Errno,
            poll::{PollFd, PollFlags, poll},
        };
        use std::os::fd::AsFd;

        // Close the reader even if a child moved out of the group and kept
        // a copy of its stdout. The reader alone owns this end of the pipe.
        while !self.stopped.load(Ordering::Relaxed) {
            let mut fds = [PollFd::new(self.stdout.as_fd(), PollFlags::POLLIN)];
            match poll(&mut fds, PROBE_POLL_MS) {
                Ok(0) | Err(Errno::EINTR) => {}
                Ok(_) => return self.stdout.read(buffer),
                Err(error) => return Err(std::io::Error::from_raw_os_error(error as i32)),
            }
        }
        Ok(0)
    }
}

#[cfg(unix)]
fn stop_child(child: &mut Child, probe: bool) {
    #[cfg(target_os = "macos")]
    let group_stopped = probe
        && i32::try_from(child.id()).is_ok_and(|pid| {
            // Signal the new process group before reaping its leader's PID.
            nix::sys::signal::killpg(
                nix::unistd::Pid::from_raw(pid),
                nix::sys::signal::Signal::SIGKILL,
            )
            .is_ok()
        });
    #[cfg(not(target_os = "macos"))]
    let group_stopped = {
        let _ = probe;
        false
    };
    if !group_stopped {
        let _ = child.kill();
    }
    let _ = child.wait();
}

#[cfg(unix)]
impl Drop for Proxy {
    fn drop(&mut self) {
        self.input.take();
        self.output.take();
        if let Some(stopped) = &self.probe_stopped {
            stopped.store(true, Ordering::Relaxed);
        }
        stop_child(&mut self.child, self.probe_stopped.is_some());
        if let Some(reader) = self.reader.take() {
            let _ = reader.join();
        }
    }
}

#[cfg(test)]
#[cfg(unix)]
pub(crate) fn test_proxy(replies: Vec<Result<Value>>) -> Proxy {
    let mut child = Command::new("/bin/cat")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let input = child.stdin.take();
    let (sender, receiver) = sync_channel(32);
    for reply in replies {
        sender.send(reply).unwrap();
    }
    drop(sender);
    Proxy {
        child,
        input,
        output: Some(receiver),
        reader: None,
        sequence: 0,
        probe_stopped: None,
    }
}

#[cfg(test)]
#[cfg(unix)]
mod tests {
    use super::*;

    #[cfg(target_os = "macos")]
    #[test]
    fn cancelled_probe_stops_a_launcher_and_its_stdout_holding_child() {
        use nix::{errno::Errno, sys::signal::kill, unistd::Pid};

        let temp = tempfile::tempdir().unwrap();
        let waiting = temp.path().join("waiting");
        let mut command = Command::new("/bin/sh");
        command
            .args([
                "-c",
                r#"read -r first; /bin/sleep 30 & printf '{"id":1,"result":%s}\n' "$!"; read -r second; /usr/bin/touch "$1"; wait"#,
                "probe-fixture",
            ])
            .arg(&waiting);
        let mut probe = Proxy::spawn_probe(&mut command).unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        let pid = probe
            .call_probe("initialize", json!({}), deadline, &|| false)
            .unwrap();
        let pid = Pid::from_raw(i32::try_from(pid.as_i64().unwrap()).unwrap());
        assert_eq!(
            probe
                .notify_probe("initialized", json!({}), deadline, &|| true)
                .unwrap_err()
                .code,
            "request_cancelled"
        );
        assert_eq!(
            probe
                .notify_probe("initialized", json!({}), Instant::now(), &|| false,)
                .unwrap_err()
                .code,
            "agent_outcome_unknown"
        );
        assert_eq!(
            probe
                .call_probe("hooks/list", json!({}), deadline, &|| waiting.exists())
                .unwrap_err()
                .code,
            "request_cancelled"
        );
        drop(probe);
        assert!(
            Instant::now() < deadline,
            "probe did not stop before its deadline"
        );

        let reaped = Instant::now() + Duration::from_secs(5);
        while kill(pid, None) != Err(Errno::ESRCH) {
            assert!(Instant::now() < reaped, "probe descendant was not reaped");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn request_error(replies: Vec<Result<Value>>) -> Error {
        test_proxy(replies)
            .call("thread/start", json!({}))
            .unwrap_err()
    }

    #[test]
    fn only_a_correlated_explicit_error_reply_proves_request_rejection() {
        for code in [-32601, -32000] {
            let error = request_error(vec![Ok(
                json!({"id":1,"error":{"code":code,"message":"refused"}}),
            )]);
            assert!(is_definite_failure(&error));
            assert_eq!(error.context["host_request_outcome"], "rejected");
        }
        let interactive = request_error(vec![Ok(
            json!({"id":99,"method":"approval/request","params":{}}),
        )]);
        assert_eq!(interactive.code, "agent_refused");
        assert!(!is_definite_failure(&interactive));
        let unavailable = request_error(vec![Err(Error::new(
            "agent_unavailable",
            "host output read failed",
        ))]);
        assert_eq!(unavailable.code, "agent_unavailable");
        assert!(!is_definite_failure(&unavailable));
        let malformed = request_error(vec![Ok(json!({"id":1,"error":null}))]);
        assert_eq!(malformed.code, "agent_unavailable");
        assert!(!is_definite_failure(&malformed));
        let unrelated = request_error(vec![Ok(
            json!({"id":2,"error":{"code":-32000,"message":"another request"}}),
        )]);
        assert_eq!(unrelated.code, "agent_outcome_unknown");
        assert!(!is_definite_failure(&unrelated));
    }
}
