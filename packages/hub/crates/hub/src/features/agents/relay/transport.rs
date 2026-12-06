//! JSON lines over a managed workspace pipe, with bounded frames and foreground ownership.

use super::{error, native::Kind, request_cancelled};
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
    time::Duration,
};

const FRAME_BYTES: usize = 1024 * 1024;

pub(super) struct Connection {
    session: ProtocolSession,
    frames: Option<Receiver<Result<Value>>>,
    reader: Option<JoinHandle<()>>,
    observation: Observation,
}

#[derive(Clone, Default)]
pub(crate) struct Observation(Arc<Mutex<Watchers>>);

#[derive(Default)]
struct Watchers {
    closed: bool,
    question: Option<QuestionWatch>,
    retire: Option<Box<dyn FnOnce() + Send>>,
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

    fn publish(&self, send: &SyncSender<Result<Value>>, frame: Result<Value>) -> bool {
        let watchers = self.watchers();
        let changed = watchers
            .question
            .as_ref()
            .filter(|question| frame.as_ref().is_ok_and(|frame| (question.matches)(frame)));
        if send.try_send(frame).is_err() {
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
    pub(super) fn new(session: ProtocolSession, kind: Kind) -> Result<Self> {
        session
            .stream
            .set_write_timeout(Some(Duration::from_millis(500)))?;
        let stream = session.stream.try_clone()?;
        let (send, frames) = mpsc::sync_channel(16);
        let observation = Observation::default();
        let source = observation.clone();
        let reader = thread::Builder::new().spawn(move || {
            read(&stream, &send, &source, kind);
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

    pub(super) fn receive(&self, timeout: Duration) -> Result<Option<Value>> {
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
}

impl Drop for Connection {
    fn drop(&mut self) {
        let _ = self.session.stream.shutdown(Shutdown::Both);
        let _ = self.session.owner.shutdown(Shutdown::Both);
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
    send: &SyncSender<Result<Value>>,
    source: &Observation,
    host: Kind,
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
                if frame.as_ref().is_ok_and(|frame| !host.relevant(frame)) {
                    continue;
                }
                let failed = frame.is_err();
                // A parked caller cannot drain the bounded queue. Overflow closes
                // the transport instead of blocking the reader before EOF.
                if !source.publish(send, frame) || failed {
                    return;
                }
            }
        }
    }
}
