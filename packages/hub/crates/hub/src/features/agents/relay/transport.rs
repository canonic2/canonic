//! JSON lines over a managed workspace pipe, with bounded frames and foreground ownership.

use super::{
    Stop, StopCheck, acp,
    adapter::MAX_TEXT_BYTES,
    agent_stopped, claude, codex, error,
    usage::{ClaudeMessages, CodexSnapshots},
};
use crate::{
    execution::process::terminal::{DATA, MAX_FRAME, read_frame, write_frame},
    features::reporting::{Outcome, Tokens},
    workspaces::{Error, Result, client::agent_terminal::ProtocolSession},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    io::{self, BufRead, Read},
    net::Shutdown,
    os::unix::net::UnixStream,
    path::Path,
    sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender},
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

const FRAME_BYTES: usize = 1024 * 1024;

/// Reader-thread protocol filter selecting frames the relay driver needs.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Filter {
    Codex,
    Claude,
    Acp,
}

impl Filter {
    fn relevant(self, frame: &Value) -> bool {
        match self {
            Self::Codex => codex::relevant(frame),
            Self::Claude => claude::relevant(frame),
            Self::Acp => acp::relevant(frame),
        }
    }
}

pub(super) struct Connection {
    session: ProtocolSession,
    frames: Option<Receiver<Result<Received>>>,
    reader: Option<JoinHandle<()>>,
    observation: Observation,
    stop: StopCheck,
}

pub(super) struct Received {
    pub(super) frame: Value,
    pub(super) at: Instant,
}

#[derive(Clone, Default)]
pub(super) struct Observation(Arc<Mutex<Option<Capture>>>);

enum Capture {
    Codex(Box<CodexCapture>),
    Acp(AcpCapture),
    Claude(ClaudeMessages),
}

impl Capture {
    fn record(&mut self, frame: &Value) {
        match self {
            Self::Codex(codex) => codex.record(frame),
            Self::Acp(acp) => acp.record(frame),
            Self::Claude(claude) => claude.record(frame),
        }
    }
}

/// Reader-thread accumulator for ACP `agent_message_chunk` notifications.
/// Capturing chunks here keeps streaming bursts and `session/load` history
/// replays out of the 16-slot protocol channel so they can never overflow the
/// transport and disconnect an active turn.
struct AcpCapture {
    session: String,
    text: String,
}

impl AcpCapture {
    fn record(&mut self, frame: &Value) {
        if frame["method"] != "session/update" {
            return;
        }
        let params = &frame["params"];
        if params["sessionId"] != self.session {
            return;
        }
        let update = &params["update"];
        if update["sessionUpdate"] == "agent_message_chunk"
            && update["content"]["type"] == "text"
            && let Some(chunk) = update["content"]["text"].as_str()
        {
            let remaining = MAX_TEXT_BYTES.saturating_sub(self.text.len());
            if remaining > 0 {
                let end = chunk.floor_char_boundary(chunk.len().min(remaining));
                self.text.push_str(&chunk[..end]);
            }
        }
    }
}

struct CodexCapture {
    thread: String,
    turn: Option<String>,
    completed: bool,
    rerouted: bool,
    snapshots: CodexSnapshots,
}

impl CodexCapture {
    fn record(&mut self, frame: &Value) {
        if self.completed {
            return;
        }
        if self.turn.is_none() && frame["id"] == 3 && frame.get("method").is_none() {
            self.turn = frame["result"]["turn"]["id"]
                .as_str()
                .filter(|id| !id.is_empty() && id.len() <= 512)
                .map(str::to_owned);
            return;
        }
        let params = &frame["params"];
        if params["threadId"] != self.thread {
            return;
        }
        let completed = frame["method"] == "turn/completed";
        let turn = if completed {
            &params["turn"]["id"]
        } else {
            &params["turnId"]
        };
        if self.turn.as_deref().is_none_or(|id| turn != id) {
            return;
        }
        match frame["method"].as_str() {
            Some("thread/tokenUsage/updated") => {
                self.snapshots.record(&params["tokenUsage"]["total"]);
            }
            Some("model/rerouted") => self.rerouted = true,
            Some("turn/completed") => self.completed = true,
            _ => {}
        }
    }
}

impl Observation {
    fn capture(&self) -> MutexGuard<'_, Option<Capture>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(super) fn bind_codex(&self, thread: &str) {
        *self.capture() = Some(Capture::Codex(Box::new(CodexCapture {
            thread: thread.to_owned(),
            turn: None,
            completed: false,
            rerouted: false,
            snapshots: CodexSnapshots::default(),
        })));
    }

    pub(super) fn bind_acp(&self, session: &str) {
        *self.capture() = Some(Capture::Acp(AcpCapture {
            session: session.to_owned(),
            text: String::new(),
        }));
    }

    pub(super) fn take_acp_text(&self) -> String {
        match self.capture().as_mut() {
            Some(Capture::Acp(acp)) => std::mem::take(&mut acp.text),
            _ => String::new(),
        }
    }

    /// Usage from the bound Claude session's `assistant` frames.
    pub(super) fn claude_usage(&self) -> (Tokens, Option<String>) {
        match self.capture().as_ref() {
            Some(Capture::Claude(claude)) => claude.total(),
            _ => (Tokens::default(), None),
        }
    }

    pub(super) fn codex_usage(&self, turn: Option<&str>) -> (CodexSnapshots, bool) {
        match self.capture().as_ref() {
            Some(Capture::Codex(capture)) if turn.is_some() && capture.turn.as_deref() == turn => {
                (capture.snapshots, capture.rerouted)
            }
            _ => Default::default(),
        }
    }

    fn publish(
        &self,
        send: &SyncSender<Result<Received>>,
        frame: Result<Value>,
        protocol: bool,
    ) -> bool {
        let at = Instant::now();
        let mut capture = self.capture();
        if let Ok(frame) = &frame {
            if let Some(active) = capture.as_mut() {
                active.record(frame);
            }
            // Telemetry and streaming text never take a slot needed by an
            // approval, withdrawal or completion, even while parked for input.
            if !protocol {
                return true;
            }
        }
        send.try_send(frame.map(|frame| Received { frame, at }))
            .is_ok()
    }
}

impl Connection {
    pub(super) fn new(
        root: &Path,
        session: ProtocolSession,
        filter: Filter,
        measure: bool,
        stop: StopCheck,
    ) -> Result<Self> {
        let (send, frames) = mpsc::sync_channel(16);
        let observation = Observation::default();
        if measure && filter == Filter::Claude {
            // Bound before the reader starts, so no early frame goes unseen.
            *observation.capture() = Some(Capture::Claude(ClaudeMessages::default()));
        }
        let source = observation.clone();
        let reader = session
            .stream
            .set_write_timeout(Some(Duration::from_millis(500)))
            .and_then(|()| session.stream.try_clone())
            .and_then(|stream| {
                thread::Builder::new().spawn(move || {
                    read(&stream, &send, &source, filter, measure);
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
            observation,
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

    pub(super) fn observation(&self) -> &Observation {
        &self.observation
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
            Ok(frame) => frame.map(Some),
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

fn read(
    stream: &UnixStream,
    send: &SyncSender<Result<Received>>,
    source: &Observation,
    filter: Filter,
    measure: bool,
) {
    let mut output = Output {
        stream,
        bytes: Vec::new(),
        read: 0,
    };
    let mut line = Vec::new();
    loop {
        line.clear();
        let limit = FRAME_BYTES as u64;
        if !matches!(
            (&mut output).take(limit).read_until(b'\n', &mut line),
            Ok(1..)
        ) {
            return;
        }
        let frame = if line.ends_with(b"\n") {
            serde_json::from_slice(&line).map_err(|_| invalid_json())
        } else if line.len() < FRAME_BYTES {
            // The pipe closed inside a line.
            return;
        } else {
            match oversized(&line, &mut output, filter) {
                Ok(()) => continue,
                Err(cause) => Err(cause),
            }
        };
        let protocol = frame.as_ref().map_or(true, |frame| filter.relevant(frame));
        let observed = frame.as_ref().is_ok_and(|frame: &Value| {
            (measure
                && filter == Filter::Codex
                && matches!(
                    frame["method"].as_str(),
                    Some("thread/tokenUsage/updated" | "model/rerouted")
                ))
                || (filter == Filter::Acp && acp::chunk_update(frame))
                || (measure && filter == Filter::Claude && frame["type"] == "assistant")
        });
        if !protocol && !observed {
            continue;
        }
        let failed = frame.is_err();
        // A parked caller cannot drain the bounded queue. Overflow closes
        // the transport instead of blocking the reader before EOF.
        if !source.publish(send, frame, protocol) || failed {
            return;
        }
    }
}

fn invalid_json() -> Error {
    error(
        "agent_protocol",
        "Native agent returned invalid protocol JSON",
    )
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

/// The fields that tell whether the relay needs a message. Parsing one skips
/// the rest of the message without keeping it. The fields it keeps are IDs and
/// names, which the agents' protocols keep short.
#[derive(Deserialize, Serialize)]
struct Envelope {
    #[serde(skip_serializing_if = "Option::is_none")]
    id: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    method: Option<String>,
    #[serde(rename = "type", skip_serializing_if = "Option::is_none")]
    kind: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    subtype: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    request_id: Option<Value>,
    params: Option<EnvelopeParams>,
}

#[derive(Deserialize, Serialize)]
struct EnvelopeParams {
    item: Option<EnvelopeItem>,
    update: Option<EnvelopeUpdate>,
}

#[derive(Deserialize, Serialize)]
struct EnvelopeItem {
    #[serde(rename = "type")]
    kind: Option<String>,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct EnvelopeUpdate {
    session_update: Option<String>,
}

/// Skips the rest of a message over the limit, such as a progress event that
/// repeats a large diff. A message the turn depends on fails the turn instead.
fn oversized(start: &[u8], output: &mut Output<'_>, filter: Filter) -> Result<()> {
    let mut message = serde_json::Deserializer::from_reader(start.chain(&mut *output));
    let envelope = Envelope::deserialize(&mut message)
        .and_then(serde_json::to_value)
        .map_err(|_| invalid_json())?;
    if filter.relevant(&envelope) || (filter == Filter::Acp && acp::chunk_update(&envelope)) {
        return Err(error(
            "agent_protocol",
            "The agent sent a request, reply or answer over Hub's 1 MiB message limit. Its work so far stays in the workspace. Inspect it, then start another turn that works in smaller steps, or use agent_start",
        ));
    }
    output.skip_until(b'\n')?;
    Ok(())
}
