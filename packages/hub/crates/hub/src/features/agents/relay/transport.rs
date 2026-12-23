//! Native protocol traffic over Hub's managed execution pipes.
use super::{Stop, StopCheck, agent_stopped, error};
use crate::{
    execution::process::terminal::{DATA, MAX_FRAME, read_frame, write_frame},
    features::reporting::Outcome,
    workspaces::{
        Error, Result,
        client::agent_terminal::{ProtocolSession, relay_feed::Feed},
    },
};
use canonic_agent_kit::{
    relay::{self, Reader},
    runtime::{Frames, Transport},
};
use serde_json::json;
use std::{
    io::{self, BufRead, Read},
    net::Shutdown,
    os::unix::net::UnixStream,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

pub(super) struct Connection {
    session: ProtocolSession,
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
        source: Reader,
        stop: StopCheck,
    ) -> Result<Self> {
        let frames = session
            .stream
            .set_write_timeout(Some(Duration::from_millis(500)))
            .and_then(|()| session.stream.try_clone())
            .and_then(|stream| {
                Frames::start(
                    source,
                    Output {
                        stream,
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

/// The agent's protocol output as one byte stream.
struct Output {
    stream: UnixStream,
    bytes: Vec<u8>,
    read: usize,
}

impl BufRead for Output {
    fn fill_buf(&mut self) -> io::Result<&[u8]> {
        while self.read == self.bytes.len() {
            match read_frame(&self.stream)? {
                Some((DATA, bytes)) => {
                    self.bytes = bytes;
                    self.read = 0;
                }
                Some(_) => {}
                None => return Ok(&[]),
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
