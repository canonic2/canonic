//! Native protocol traffic over Hub's managed execution pipes.
use super::{Stop, StopCheck, agent_stopped, error, protocol_error};
use crate::{
    execution::process::terminal::{DATA, MAX_FRAME, read_frame, write_frame},
    features::reporting::Outcome,
    workspaces::{Error, Result, client::agent_terminal::ProtocolSession},
};
use canonic_agent_kit::relay::{self, FRAME_BYTES, Reader, Received};
use serde_json::{Value, json};
use std::{
    io::{self, BufRead, Read},
    net::Shutdown,
    os::unix::net::UnixStream,
    path::Path,
    sync::mpsc::{self, Receiver, RecvTimeoutError},
    thread::{self, JoinHandle},
    time::Duration,
};

pub(super) struct Connection {
    session: ProtocolSession,
    frames: Option<Receiver<relay::Result<Received>>>,
    reader: Option<JoinHandle<()>>,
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
        let (send, frames) = mpsc::sync_channel(16);
        let reader = session
            .stream
            .set_write_timeout(Some(Duration::from_millis(500)))
            .and_then(|()| session.stream.try_clone())
            .and_then(|stream| {
                thread::Builder::new().spawn(move || {
                    source.read(
                        Output {
                            stream: &stream,
                            bytes: Vec::new(),
                            read: 0,
                        },
                        &send,
                    );
                })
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
            frames: Some(frames),
            reader: Some(reader),
            stop,
        })
    }

    pub(super) fn execution(&self) -> &str {
        &self.session.execution
    }

    pub(super) fn execution_error(&self, root: &Path, cause: Error) -> Error {
        if !matches!(cause.code.as_str(), "agent_disconnected" | "io_error") {
            return cause;
        }
        self.session
            .failure(root, || self.stop().is_some())
            .or_else(|| self.stop().map(Stop::error))
            .or_else(|| {
                self.stop_reason(root)
                    .map(|reason| agent_stopped(self.execution(), &reason))
            })
            .unwrap_or(cause)
    }

    /// Ends the agent of a turn Hub cannot continue, and records why.
    pub(super) fn end(&self, root: &Path, reason: &str) {
        self.session.end(root, reason);
    }

    /// The outcome of a turn the agent reported as ended, after ending its
    /// process to match. A recorded stop makes the turn cancelled, whatever
    /// the agent reported, and its reason is returned too.
    pub(super) fn settle(&self, root: &Path, outcome: Outcome) -> (Outcome, Option<String>) {
        if outcome == Outcome::Completed {
            self.session.end(root, "completed");
        }
        match self.stop_reason(root) {
            Some(reason) => (Outcome::Cancelled, Some(reason)),
            None => (outcome, None),
        }
    }

    /// Why someone stopped the agent's execution, if they did.
    pub(super) fn stop_reason(&self, root: &Path) -> Option<String> {
        self.session.stop_reason(root)
    }

    pub(super) fn stop(&self) -> Option<Stop> {
        (self.stop)()
    }

    pub(super) fn send(&mut self, frame: &Value) -> Result<()> {
        let mut bytes = serde_json::to_vec(frame)?;
        if bytes.len() >= FRAME_BYTES {
            return Err(error(
                "agent_protocol",
                "Native protocol input exceeds the frame limit",
            ));
        }
        bytes.push(b'\n');
        // A cancellation that has been signalled before this delivery point
        // wins, even if a native startup reply arrived during a blocking read.
        if let Some(stop) = self.stop() {
            return Err(stop.error());
        }
        for chunk in bytes.chunks(MAX_FRAME) {
            write_frame(&self.session.stream, DATA, chunk)?;
        }
        Ok(())
    }

    pub(super) fn receive(&self, timeout: Duration) -> Result<Option<Received>> {
        match self
            .frames
            .as_ref()
            .expect("live receiver")
            .recv_timeout(timeout)
        {
            Ok(frame) => frame.map(Some).map_err(protocol_error),
            Err(RecvTimeoutError::Timeout) => Ok(None),
            Err(RecvTimeoutError::Disconnected) => Err(error(
                "agent_disconnected",
                "The child agent closed its native protocol connection",
            )),
        }
    }

    /// Release native execution ownership without waiting for reporting.
    pub(super) fn shutdown(&self) {
        let _ = self.session.stream.shutdown(Shutdown::Both);
        let _ = self.session.owner.shutdown(Shutdown::Both);
    }
}

impl Drop for Connection {
    fn drop(&mut self) {
        self.shutdown();
        self.frames.take();
        if let Some(reader) = self.reader.take() {
            let _ = reader.join();
        }
    }
}

/// The agent's protocol output as one byte stream.
struct Output<'a> {
    stream: &'a UnixStream,
    bytes: Vec<u8>,
    read: usize,
}

impl BufRead for Output<'_> {
    fn fill_buf(&mut self) -> io::Result<&[u8]> {
        while self.read == self.bytes.len() {
            match read_frame(self.stream)? {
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

impl Read for Output<'_> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let count = self.fill_buf()?.read(buffer)?;
        self.consume(count);
        Ok(count)
    }
}
