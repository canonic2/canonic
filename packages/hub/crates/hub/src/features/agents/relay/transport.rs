//! Native protocol traffic over Hub's managed execution pipes.
use super::{Provider, Stop, StopCheck, agent_stopped, error};
use crate::{
    execution::process::terminal::{DATA, MAX_FRAME, STDERR, read_frame, write_frame},
    features::reporting::Outcome,
    workspaces::{
        Error, Result,
        client::agent_terminal::{ProtocolSession, relay_feed::Feed},
    },
};
use canonic_agent_kit::{
    claude::launcher::{self, Refusal},
    relay::{self, Reader},
    runtime::{Frames, Transport},
};
use serde_json::json;
use std::{
    collections::VecDeque,
    io::{self, BufRead, Read},
    net::Shutdown,
    os::unix::net::UnixStream,
    path::{Path, PathBuf},
    sync::{Arc, OnceLock},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

pub(super) struct Connection {
    session: ProtocolSession,
    startup: Option<Arc<OnceLock<Vec<u8>>>>,
    frames: Frames,
    root: PathBuf,
    stop: StopCheck,
}

impl Connection {
    #[cfg(test)]
    pub(super) fn set_stop(&mut self, stop: Stop) {
        self.stop = std::sync::Arc::new(move || Some(stop));
    }
    pub(super) fn new(
        root: &Path,
        session: ProtocolSession,
        provider: Provider,
        source: Reader,
        stop: StopCheck,
    ) -> Result<Self> {
        let startup = (provider == Provider::Claude).then(|| Arc::new(OnceLock::new()));
        let frames = session
            .stream
            .set_write_timeout(Some(Duration::from_millis(500)))
            .and_then(|()| session.stream.try_clone())
            .and_then(|stream| {
                Frames::start(
                    source,
                    Output {
                        stream,
                        startup: startup.clone(),
                        tail: VecDeque::new(),
                        bytes: Vec::new(),
                        read: 0,
                    },
                )
            })
            .map_err(|cause| {
                // Returning drops the owner, so record the reason first.
                session.end(root, "relay_failed");
                let mut error = error(
                    "agent_relay_setup",
                    &format!("Hub started the agent but could not set up its relay: {cause}"),
                );
                error
                    .context
                    .insert("execution".into(), json!(session.execution));
                error
            })?;
        Ok(Self {
            session,
            startup,
            frames,
            root: root.to_owned(),
            stop,
        })
    }

    pub(super) fn execution(&self) -> &str {
        &self.session.execution
    }

    /// The turn's milestones, when its session serves them.
    pub(super) fn feed(&self) -> Option<&Arc<Feed>> {
        self.session.feed()
    }

    pub(super) fn execution_error(&self, cause: Error) -> Error {
        if !matches!(cause.code.as_str(), "agent_disconnected" | "io_error") {
            return cause;
        }
        self.session
            .failure(&self.root, || self.stop().is_some())
            .map(|mut failure| {
                if let Some(bytes) = self.startup.as_ref().and_then(|slot| slot.get()) {
                    explain_refusal(&mut failure, bytes);
                }
                failure
            })
            .or_else(|| self.stop().map(Stop::error))
            .or_else(|| {
                self.stop_reason()
                    .map(|reason| agent_stopped(self.execution(), &reason))
            })
            .unwrap_or(cause)
    }

    /// Ends the agent of a turn Hub cannot continue, and records why.
    pub(super) fn end(&self, reason: &str) {
        self.session.end(&self.root, reason);
    }

    /// The outcome of a turn the agent reported as ended, after ending its
    /// process to match. A recorded stop makes the turn cancelled, whatever
    /// the agent reported, and its reason is returned too.
    pub(super) fn settle(&self, outcome: Outcome) -> (Outcome, Option<String>) {
        if outcome == Outcome::Completed {
            self.session.end(&self.root, "completed");
        }
        match self.stop_reason() {
            Some(reason) => (Outcome::Cancelled, Some(reason)),
            None => (outcome, None),
        }
    }

    /// Why someone stopped the agent's execution, if they did.
    pub(super) fn stop_reason(&self) -> Option<String> {
        self.session.stop_reason(&self.root)
    }

    pub(super) fn stop(&self) -> Option<Stop> {
        (self.stop)()
    }

    pub(super) fn send(&mut self, frame: &serde_json::Value) -> Result<()> {
        canonic_agent_kit::runtime::send(self, frame).map_err(super::protocol_error)
    }

    /// Release native execution ownership without waiting for reporting.
    pub(super) fn shutdown(&self) {
        let _ = self.session.stream.shutdown(Shutdown::Both);
        let _ = self.session.owner.shutdown(Shutdown::Both);
    }
}

impl Transport for Connection {
    fn frames(&self) -> &Frames {
        &self.frames
    }

    fn check(&self) -> relay::Result<()> {
        if let Some(stop) = self.stop() {
            let err = stop.error();
            return Err(relay::Error {
                code: err.code,
                message: err.message,
            });
        }
        Ok(())
    }

    fn stopped(&self) -> bool {
        self.stop_reason().is_some()
    }

    fn write(&mut self, line: &[u8]) -> relay::Result<()> {
        for chunk in line.chunks(MAX_FRAME) {
            write_frame(&self.session.stream, DATA, chunk)?;
        }
        Ok(())
    }
}

impl Drop for Connection {
    fn drop(&mut self) {
        self.shutdown();
        self.frames.join();
    }
}

fn reset_ms(text: &str) -> Option<i64> {
    let seconds = crate::features::reporting::time::instant(text).ok()?;
    // The report parser validates fractions and offsets but returns whole seconds.
    let fraction = text.split_once('.').map_or("", |(_, part)| part);
    let millis = fraction
        .bytes()
        .take_while(u8::is_ascii_digit)
        .chain(std::iter::repeat(b'0'))
        .take(3)
        .fold(0, |total, byte| total * 10 + i64::from(byte - b'0'));
    i64::try_from(seconds)
        .ok()?
        .checked_mul(1000)?
        .checked_add(millis)
}

fn explain_refusal(failure: &mut Error, bytes: &[u8]) {
    if failure
        .context
        .get("reason")
        .and_then(serde_json::Value::as_str)
        != Some("target_failed")
    {
        return;
    }
    let code = failure
        .context
        .get("exit_code")
        .and_then(serde_json::Value::as_i64)
        .and_then(|value| i32::try_from(value).ok());
    let Ok(now) = SystemTime::now().duration_since(UNIX_EPOCH) else {
        return;
    };
    let now = i64::try_from(now.as_millis()).unwrap_or(i64::MAX);
    let detail = match launcher::refusal(code, false, bytes, now, reset_ms) {
        Some(Refusal::Root) => "Claude Code refused to bypass permissions under root or sudo.",
        Some(Refusal::Usage { reset_ms }) => {
            if let Some(reset) = reset_ms {
                failure
                    .context
                    .insert("usage_reset_ms".into(), json!(reset));
            }
            "The Claude launcher refused to start because of a usage limit."
        }
        None => return,
    };
    failure
        .context
        .entry("detail".to_owned())
        .or_insert_with(|| json!(detail));
}

/// The agent's protocol output as one byte stream.
struct Output {
    stream: UnixStream,
    // Only publish the tail on clean pipe EOF with no protocol output.
    startup: Option<Arc<OnceLock<Vec<u8>>>>,
    tail: VecDeque<u8>,
    bytes: Vec<u8>,
    read: usize,
}

impl BufRead for Output {
    fn fill_buf(&mut self) -> io::Result<&[u8]> {
        while self.read == self.bytes.len() {
            match read_frame(&self.stream)? {
                Some((DATA, bytes)) => {
                    if !bytes.is_empty() && self.startup.take().is_some() {
                        self.tail = VecDeque::new();
                    }
                    self.bytes = bytes;
                    self.read = 0;
                }
                Some((STDERR, bytes)) if self.startup.is_some() => {
                    const LIMIT: usize = 8192;
                    let tail = &bytes[bytes.len().saturating_sub(LIMIT)..];
                    self.tail
                        .drain(..(self.tail.len() + tail.len()).saturating_sub(LIMIT));
                    self.tail.extend(tail);
                }
                Some(_) => {}
                None => {
                    if let Some(slot) = self.startup.take() {
                        let _ = slot.set(std::mem::take(&mut self.tail).into());
                    }
                    return Ok(&[]);
                }
            }
        }
        Ok(&self.bytes[self.read..])
    }

    fn consume(&mut self, amount: usize) {
        self.read += amount;
    }
}

impl Read for Output {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let count = self.fill_buf()?.read(buffer)?;
        self.consume(count);
        Ok(count)
    }
}
