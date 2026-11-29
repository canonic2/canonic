//! Bounded newline JSON transport. It owns only its proxy, never the agent host.

use super::model::{HostInfo, Observation};
use crate::workspaces::{Error, Result};
use serde_json::{Value, json};
use std::{
    io::{BufRead, BufReader, Read, Write},
    path::Path,
    process::{Child, ChildStdin, Command, Stdio},
    sync::mpsc::{Receiver, sync_channel},
    thread::JoinHandle,
    time::{Duration, Instant},
};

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

pub(crate) struct Proxy {
    child: Child,
    input: Option<ChildStdin>,
    output: Option<Receiver<Result<Value>>>,
    reader: Option<JoinHandle<()>>,
    sequence: u64,
}

impl Proxy {
    pub(crate) fn codex(socket: &Path) -> Result<Self> {
        #[cfg(unix)]
        {
            use std::os::unix::fs::{FileTypeExt, MetadataExt};
            let metadata = std::fs::symlink_metadata(socket)?;
            if !metadata.file_type().is_socket() || metadata.uid() != nix::unistd::getuid().as_raw()
            {
                return Err(Error::new(
                    "agent_unavailable",
                    "select an existing current-user Codex control socket",
                ));
            }
        }
        let mut child = Command::new("codex")
            .args(["app-server", "proxy", "--sock"])
            .arg(socket)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|_| {
                Error::new(
                    "agent_unavailable",
                    "cannot start the Codex control-socket proxy; check the installed CLI",
                )
            })?;
        let input = child.stdin.take();
        #[cfg(unix)]
        if let Some(input) = &input
            && nix::fcntl::fcntl(
                input,
                nix::fcntl::FcntlArg::F_SETFL(nix::fcntl::OFlag::O_NONBLOCK),
            )
            .is_err()
        {
            let _ = child.kill();
            let _ = child.wait();
            return Err(Error::new(
                "agent_unavailable",
                "cannot configure bounded proxy input",
            ));
        }
        let stdout = child.stdout.take().expect("piped protocol output");
        let (sender, receiver) = sync_channel(32);
        let reader = std::thread::spawn(move || {
            let mut reader = BufReader::new(stdout);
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
                                Error::new(
                                    "agent_unavailable",
                                    "host returned invalid protocol JSON",
                                )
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
        });
        Ok(Self {
            child,
            input,
            output: Some(receiver),
            reader: Some(reader),
            sequence: 0,
        })
    }

    pub(crate) fn notify(&mut self, method: &str, params: Value) -> Result<()> {
        let mut frame = json!({"method":method});
        frame["params"] = params;
        self.write(&frame)
    }

    fn write(&mut self, value: &Value) -> Result<()> {
        self.write_until(value, Instant::now() + Duration::from_secs(10))
    }

    fn write_until(&mut self, value: &Value, deadline: Instant) -> Result<()> {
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
                    #[cfg(unix)]
                    {
                        use std::os::fd::AsFd;
                        let mut fds = [nix::poll::PollFd::new(
                            input.as_fd(),
                            nix::poll::PollFlags::POLLOUT,
                        )];
                        nix::poll::poll(
                            &mut fds,
                            u16::try_from(remaining.as_millis().min(100)).unwrap_or(100),
                        )
                        .map_err(|_| {
                            Error::new("agent_outcome_unknown", "host input readiness failed")
                        })?;
                    }
                    #[cfg(not(unix))]
                    {
                        let _ = remaining;
                        return Err(error.into());
                    }
                }
                Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
                Err(error) => return Err(error.into()),
            }
        }
        Ok(())
    }

    pub(crate) fn call(&mut self, method: &str, params: Value) -> Result<Value> {
        self.sequence += 1;
        let id = self.sequence;
        let mut frame = json!({"id":id,"method":method});
        frame["params"] = params;
        let deadline = Instant::now() + Duration::from_secs(10);
        self.write_until(&frame, deadline).map_err(|_| {
            Error::new(
                "agent_outcome_unknown",
                "host connection failed during request transmission",
            )
        })?;
        loop {
            let remaining = deadline
                .checked_duration_since(Instant::now())
                .ok_or_else(|| {
                    Error::new(
                        "agent_outcome_unknown",
                        "host reply deadline elapsed; inspect the operation before retrying",
                    )
                })?;
            let value = self
                .output
                .as_ref()
                .expect("connected proxy")
                .recv_timeout(remaining)
                .map_err(|_| {
                    Error::new(
                        "agent_outcome_unknown",
                        "host reply was lost; inspect the operation before retrying",
                    )
                })??;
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

impl Drop for Proxy {
    fn drop(&mut self) {
        self.input.take();
        self.output.take();
        let _ = self.child.kill();
        let _ = self.child.wait();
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
    }
}

#[cfg(test)]
#[cfg(unix)]
mod tests {
    use super::*;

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
