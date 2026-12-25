//! Bounded JSON lines with protocol-aware filtering before queue admission.
use super::{
    Error, Result, acp,
    adapter::MAX_TEXT_BYTES,
    claude, codex, error,
    usage::{ClaudeMessages, CodexSnapshots},
};
use crate::usage::Tokens;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    io::{BufRead, Read},
    sync::{
        Arc, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicU64, Ordering},
        mpsc::{self, Receiver, SyncSender},
    },
    time::Instant,
};
pub const FRAME_BYTES: usize = 1024 * 1024;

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

pub struct Received {
    pub frame: Value,
    pub at: Instant,
}

/// Opt-in copies of private native frames before protocol filtering, including
/// history, tool arguments, thoughts, questions and child updates. Keep a
/// separate channel per trust boundary. Slow observers never block approvals.
#[derive(Clone)]
pub struct Monitor {
    sender: SyncSender<Received>,
    dropped: Arc<AtomicU64>,
}

impl Monitor {
    /// Choose how many complete frames the application will buffer.
    #[must_use]
    pub fn channel(capacity: usize) -> (Self, Receiver<Received>) {
        let (sender, receiver) = mpsc::sync_channel(capacity);
        (
            Self {
                sender,
                dropped: Arc::default(),
            },
            receiver,
        )
    }

    /// Records lost to a full or disconnected observation channel.
    #[must_use]
    pub fn dropped(&self) -> u64 {
        self.dropped.load(Ordering::Relaxed)
    }

    fn record(&self, frame: &Value) {
        if self
            .sender
            .try_send(Received {
                frame: frame.clone(),
                at: Instant::now(),
            })
            .is_err()
        {
            self.dropped.fetch_add(1, Ordering::Relaxed);
        }
    }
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
        if update["_meta"].get("opencode/child-session").is_none()
            && update["sessionUpdate"] == "agent_message_chunk"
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
    pub(super) fn new(filter: Filter, measure: bool) -> Self {
        let observation = Self::default();
        if measure && filter == Filter::Claude {
            *observation.capture() = Some(Capture::Claude(ClaudeMessages::default()));
        }
        observation
    }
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

/// The sole reader of a turn's stdout. Drop the sender on return.
pub struct Reader {
    pub(super) monitor: Option<Monitor>,
    pub(super) source: Observation,
    pub(super) filter: Filter,
    pub(super) measure: bool,
}
impl Reader {
    /// Copy private frames to the host's bounded channel before filtering.
    #[must_use]
    pub fn monitor(mut self, monitor: Monitor) -> Self {
        self.monitor = Some(monitor);
        self
    }

    pub fn read(self, mut output: impl BufRead, send: &SyncSender<Result<Received>>) {
        let Self {
            monitor,
            source,
            filter,
            measure,
        } = self;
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
            if let (Some(monitor), Ok(value)) = (&monitor, &frame) {
                monitor.record(value);
            }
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
}
fn invalid_json() -> Error {
    error(
        "agent_protocol",
        "Native agent returned invalid protocol JSON",
    )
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
fn oversized(start: &[u8], output: &mut impl BufRead, filter: Filter) -> Result<()> {
    let mut message = serde_json::Deserializer::from_reader(start.chain(&mut *output));
    let envelope = Envelope::deserialize(&mut message)
        .and_then(serde_json::to_value)
        .map_err(|_| invalid_json())?;
    if filter.relevant(&envelope) || (filter == Filter::Acp && acp::chunk_update(&envelope)) {
        return Err(error(
            "agent_protocol",
            "The agent sent a request, reply or answer over the 1 MiB message limit. Inspect any partial work before starting another turn",
        ));
    }
    output.skip_until(b'\n')?;
    Ok(())
}
