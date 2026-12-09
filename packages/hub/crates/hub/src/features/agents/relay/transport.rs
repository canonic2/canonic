//! JSON lines over a managed workspace pipe, with bounded frames and foreground ownership.

use super::{error, native::Kind, request_cancelled, usage::CodexSnapshots};
use crate::{
    execution::process::terminal::{DATA, MAX_FRAME, read_frame, write_frame},
    workspaces::{Error, Result, client::agent_terminal::ProtocolSession},
};
use canonic_mcp_kit::stdio::Context;
use serde_json::Value;
use std::{
    net::Shutdown,
    path::Path,
    sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender},
    sync::{
        Arc, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicBool, Ordering},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

const FRAME_BYTES: usize = 1024 * 1024;

pub(super) struct Connection {
    session: ProtocolSession,
    frames: Option<Receiver<Result<Received>>>,
    reader: Option<JoinHandle<()>>,
    observation: Observation,
}

pub(super) struct Received {
    pub(super) frame: Value,
    pub(super) at: Instant,
}

#[derive(Clone, Default)]
pub(crate) struct Observation(Arc<Mutex<Watchers>>);

#[derive(Default)]
struct Watchers {
    closed: bool,
    question: Option<QuestionWatch>,
    retire: Option<Box<dyn FnOnce() + Send>>,
    codex: Option<CodexCapture>,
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

struct QuestionWatch {
    changed: Arc<AtomicBool>,
    matches: Box<dyn Fn(&Value) -> bool + Send>,
}

impl Observation {
    fn watchers(&self) -> MutexGuard<'_, Watchers> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(super) fn watch_question(
        &self,
        matches: impl Fn(&Value) -> bool + Send + 'static,
    ) -> Arc<AtomicBool> {
        let mut watchers = self.watchers();
        let changed = Arc::new(AtomicBool::new(watchers.closed));
        watchers.question = Some(QuestionWatch {
            changed: changed.clone(),
            matches: Box::new(matches),
        });
        changed
    }

    pub(crate) fn on_close(&self, retire: impl FnOnce() + Send + 'static) -> bool {
        let mut watchers = self.watchers();
        if watchers.closed {
            drop(watchers);
            retire();
            false
        } else {
            watchers.retire = Some(Box::new(retire));
            true
        }
    }

    pub(super) fn bind_codex(&self, thread: &str) {
        self.watchers().codex = Some(CodexCapture {
            thread: thread.to_owned(),
            turn: None,
            completed: false,
            rerouted: false,
            snapshots: CodexSnapshots::default(),
        });
    }

    pub(super) fn codex_usage(&self, turn: Option<&str>) -> (CodexSnapshots, bool) {
        self.watchers()
            .codex
            .as_ref()
            .filter(|capture| turn.is_some() && capture.turn.as_deref() == turn)
            .map_or_else(Default::default, |capture| {
                (capture.snapshots, capture.rerouted)
            })
    }

    fn publish(
        &self,
        send: &SyncSender<Result<Received>>,
        frame: Result<Value>,
        protocol: bool,
    ) -> bool {
        let at = Instant::now();
        let mut watchers = self.watchers();
        if let Ok(frame) = &frame {
            if let Some(codex) = watchers.codex.as_mut() {
                codex.record(frame);
            }
            // Telemetry never takes a slot needed by an approval, withdrawal
            // or completion, even while the caller is parked for input.
            if !protocol {
                return true;
            }
        }
        let changed = watchers
            .question
            .as_ref()
            .filter(|question| frame.as_ref().is_ok_and(|frame| (question.matches)(frame)));
        if send
            .try_send(frame.map(|frame| Received { frame, at }))
            .is_err()
        {
            return false;
        }
        // Arm and publish under one lock. A newly armed caller can drain everything
        // published before the watch, and a wake observes the queued frame.
        if let Some(question) = changed {
            question.changed.store(true, Ordering::Release);
        }
        true
    }

    fn finish(&self) {
        let retire = {
            let mut watchers = self.watchers();
            watchers.closed = true;
            if let Some(question) = watchers.question.take() {
                question.changed.store(true, Ordering::Release);
            }
            watchers.retire.take()
        };
        if let Some(retire) = retire {
            retire();
        }
    }
}

impl Connection {
    pub(super) fn new(session: ProtocolSession, kind: Kind, measure: bool) -> Result<Self> {
        session
            .stream
            .set_write_timeout(Some(Duration::from_millis(500)))?;
        let stream = session.stream.try_clone()?;
        let (send, frames) = mpsc::sync_channel(16);
        let observation = Observation::default();
        let source = observation.clone();
        let reader = thread::Builder::new().spawn(move || {
            read(&stream, &send, &source, kind, measure);
            drop(send);
            source.finish();
        })?;
        Ok(Self {
            session,
            frames: Some(frames),
            reader: Some(reader),
            observation,
        })
    }

    pub(super) fn execution(&self) -> &str {
        &self.session.execution
    }

    pub(super) fn execution_error(&self, root: &Path, context: &Context, cause: Error) -> Error {
        if !matches!(cause.code.as_str(), "agent_disconnected" | "io_error") {
            return cause;
        }
        let cancelled = || context.check().is_err();
        self.session
            .failure(root, cancelled)
            .or_else(|| cancelled().then(request_cancelled))
            .unwrap_or(cause)
    }

    pub(super) fn observation(&self) -> &Observation {
        &self.observation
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

    /// Release native execution ownership without waiting for reporting or the
    /// reader's close callback, which may itself be dropping the pending run.
    pub(super) fn shutdown(&self) {
        let _ = self.session.stream.shutdown(Shutdown::Both);
        let _ = self.session.owner.shutdown(Shutdown::Both);
    }
}

impl Drop for Connection {
    fn drop(&mut self) {
        self.shutdown();
        self.frames.take();
        // Transport-driven retirement can drop the run on this reader itself.
        if let Some(reader) = self.reader.take()
            && reader.thread().id() != thread::current().id()
        {
            let _ = reader.join();
        }
    }
}

fn read(
    stream: &std::os::unix::net::UnixStream,
    send: &SyncSender<Result<Received>>,
    source: &Observation,
    host: Kind,
    measure: bool,
) {
    let mut line = Vec::new();
    while let Ok(Some((kind, bytes))) = read_frame(stream) {
        if kind != DATA {
            continue;
        }
        for part in bytes.split_inclusive(|byte| *byte == b'\n') {
            if line.len() + part.len() > FRAME_BYTES {
                let _ = source.publish(
                    send,
                    Err(error(
                        "agent_protocol",
                        "Native protocol output exceeds the frame limit",
                    )),
                    true,
                );
                return;
            }
            line.extend_from_slice(part);
            if part.ends_with(b"\n") {
                let frame: Result<Value> = serde_json::from_slice(&line).map_err(|_| {
                    error(
                        "agent_protocol",
                        "Native agent returned invalid protocol JSON",
                    )
                });
                line.clear();
                let protocol = frame.as_ref().map_or(true, |frame| host.relevant(frame));
                let telemetry = measure
                    && host == Kind::Codex
                    && frame.as_ref().is_ok_and(|frame| {
                        matches!(
                            frame["method"].as_str(),
                            Some("thread/tokenUsage/updated" | "model/rerouted")
                        )
                    });
                if !protocol && !telemetry {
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
}
