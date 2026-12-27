//! Drive a real stdio server from a test without opening a socket or
//! redirecting the process streams. Each host owns a single connection.
//!
//! Send requests and receive events separately so a test can respond to an
//! elicitation, cancel after progress, or observe interleaved request IDs.
//! The host never acknowledges or retries a message on the caller's behalf.

use crate::{
    Catalog, json, rpc,
    stdio::{self, Handler, Options, ServeError},
};
use serde_json::Value;
use std::{
    io::{self, BufReader, Cursor, Read, Write},
    sync::{
        Arc,
        mpsc::{self, Receiver, RecvTimeoutError, SyncSender, TrySendError},
    },
    thread::{self, JoinHandle},
    time::Duration,
};

/// Maximum buffered frames in each direction, in addition to the driver queues.
pub const QUEUE_CAPACITY: usize = 32;

/// Failure of the test connection. Protocol error replies arrive as JSON.
#[derive(Debug, thiserror::Error)]
pub enum HostError {
    /// The server thread could not start.
    #[error("cannot start in-memory MCP server")]
    Spawn(#[source] io::Error),
    /// The host message could not be encoded within the session input limit.
    #[error(transparent)]
    Encode(#[from] json::EncodeError),
    /// No frame was accepted. Drain pending replies before submitting more.
    #[error("in-memory MCP input queue is full")]
    Full,
    /// The requested direction has closed.
    #[error("in-memory MCP stream closed")]
    Closed,
    /// The specified wait elapsed.
    #[error("timed out waiting for the in-memory MCP server")]
    Timeout,
    /// The top-level server thread panicked.
    #[error("in-memory MCP server panicked")]
    Panicked,
    /// The stdio driver stopped with an error.
    #[error(transparent)]
    Server(#[from] ServeError),
}

/// The host end of a bounded in-memory connection to [`stdio::serve`].
///
/// Dropping the host closes its pipes without waiting. Use [`Host::finish`]
/// to check the server's exit and collect any final replies.
#[must_use]
pub struct Host {
    input: Option<SyncSender<Vec<u8>>>,
    input_limit: usize,
    output: Receiver<Value>,
    done: Receiver<()>,
    server: JoinHandle<Result<(), ServeError>>,
}

impl Host {
    /// Starts the supplied handler on private pipes using the original driver
    /// options, including the worker lanes and optional modern protocol.
    ///
    /// # Errors
    ///
    /// Returns [`HostError::Spawn`] if the thread cannot start. Check
    /// [`Self::finish`] for configuration and other driver errors.
    pub fn start(
        handler: Arc<impl Handler>,
        catalog: Arc<Catalog>,
        options: Options,
    ) -> Result<Self, HostError> {
        let (input, frames) = mpsc::sync_channel(QUEUE_CAPACITY);
        let (lines, output) = mpsc::sync_channel(QUEUE_CAPACITY);
        let (finished, done) = mpsc::sync_channel(1);
        let input_limit = options.session.max_message_bytes;
        let server = thread::Builder::new()
            .name("mcp-test-server".into())
            .spawn(move || {
                let reader = Input {
                    frames,
                    current: Cursor::default(),
                };
                let writer = Output {
                    lines,
                    buffer: Vec::new(),
                    limit: options.max_output_bytes,
                };
                let result =
                    stdio::serve(handler, catalog, BufReader::new(reader), writer, &options);
                let _ = finished.send(());
                result
            })
            .map_err(HostError::Spawn)?;
        Ok(Self {
            input: Some(input),
            input_limit,
            output,
            done,
            server,
        })
    }

    /// Enqueues one JSON message without waiting for a reply.
    ///
    /// # Errors
    ///
    /// Returns [`HostError::Encode`] for excessive input, [`HostError::Full`]
    /// for a full queue, or [`HostError::Closed`] after closing the input.
    pub fn send(&self, value: &Value) -> Result<(), HostError> {
        let input = self.input.as_ref().ok_or(HostError::Closed)?;
        let mut bytes = json::encode(value, self.input_limit)?;
        bytes.push(b'\n');
        input.try_send(bytes).map_err(|error| match error {
            TrySendError::Full(_) => HostError::Full,
            TrySendError::Disconnected(_) => HostError::Closed,
        })
    }

    /// Sends a request with an explicit ID. Include modern metadata in
    /// `params` for a handshake-free call.
    ///
    /// # Errors
    ///
    /// As for [`Self::send`].
    pub fn request(&self, id: Value, method: &str, params: Value) -> Result<(), HostError> {
        self.send(&rpc::request(id, method, params))
    }

    /// Asks the server to cancel an outstanding request.
    ///
    /// # Errors
    ///
    /// As for [`Self::send`].
    pub fn cancel(&self, id: Value) -> Result<(), HostError> {
        let mut params = serde_json::json!({});
        params["requestId"] = id;
        self.send(&rpc::notification("notifications/cancelled", params))
    }

    /// Receives the next message in wire order, including notifications.
    ///
    /// # Errors
    ///
    /// Returns [`HostError::Timeout`] if no message arrived before the wait
    /// elapsed, or [`HostError::Closed`] when the driver closed its output.
    /// Call [`Self::finish`] for the driver's terminal result.
    pub fn recv(&self, wait: Duration) -> Result<Value, HostError> {
        self.output.recv_timeout(wait).map_err(|error| match error {
            RecvTimeoutError::Timeout => HostError::Timeout,
            RecvTimeoutError::Disconnected => HostError::Closed,
        })
    }

    /// Signals EOF after queued messages. The output stays readable.
    pub fn close(&mut self) {
        self.input = None;
    }

    /// Closes input, waits for shutdown and returns any unread messages.
    ///
    /// # Errors
    ///
    /// Returns a server error (including output overflow), a thread panic,
    /// or a timeout. A timeout drops the pipes and detaches the thread. The
    /// test handler remains responsible for cooperative cancellation.
    pub fn finish(mut self, wait: Duration) -> Result<Vec<Value>, HostError> {
        self.close();
        if matches!(self.done.recv_timeout(wait), Err(RecvTimeoutError::Timeout)) {
            return Err(HostError::Timeout);
        }
        self.server.join().map_err(|_| HostError::Panicked)??;
        Ok(self.output.into_iter().collect())
    }
}

struct Input {
    frames: Receiver<Vec<u8>>,
    current: Cursor<Vec<u8>>,
}

impl Read for Input {
    fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
        if bytes.is_empty() {
            return Ok(0);
        }
        if self.current.position() == self.current.get_ref().len() as u64 {
            let Ok(frame) = self.frames.recv() else {
                return Ok(0);
            };
            self.current = Cursor::new(frame);
        }
        self.current.read(bytes)
    }
}

struct Output {
    lines: SyncSender<Value>,
    buffer: Vec<u8>,
    limit: usize,
}

impl Write for Output {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        for part in bytes.split_inclusive(|b| *b == b'\n') {
            let chunk = part.strip_suffix(b"\n").unwrap_or(part);
            if chunk.len() > self.limit.saturating_sub(self.buffer.len()) {
                return Err(io::Error::other("MCP output frame exceeds byte limit"));
            }
            self.buffer.extend_from_slice(chunk);
            if chunk.len() != part.len() {
                let message = json::parse(&self.buffer, self.limit).map_err(io::Error::other)?;
                self.buffer.clear();
                self.lines.try_send(message).map_err(|error| match error {
                    TrySendError::Full(_) => io::Error::other("in-memory MCP output queue is full"),
                    TrySendError::Disconnected(_) => io::ErrorKind::BrokenPipe.into(),
                })?;
            }
        }
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}
