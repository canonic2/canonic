//! Payload-free handler spans with consumer-owned export.

use super::{Layer, Next};
use crate::stdio::{MAX_OBSERVATION_BUFFER, ObservationError, Outcome, Request};
use std::{
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
        mpsc::{self, Receiver, SyncSender},
    },
    time::{Duration, Instant},
};

/// How a handler invocation exited, before result validation or delivery.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SpanStatus {
    /// The handler returned an ordinary result.
    Returned,
    /// The handler returned a protocol or application failure.
    Failed,
    /// Waiting for additional user or host input.
    Waiting,
    /// Cancellation or deadline observed by the end of the call.
    Interrupted,
    /// The handler unwound through the layer.
    Panicked,
}

/// A completed handler interval. No request ID, arguments, URLs, tool
/// names, credentials, baggage, vendor metadata or results are captured.
#[derive(Debug, Clone)]
pub struct OperationSpan {
    /// Fixed request category.
    pub operation: &'static str,
    /// Correlation with lifecycle observations, when enabled.
    pub observation_ids: Option<(u64, u64)>,
    /// Validated inbound W3C trace ID, if present.
    pub trace_id: Option<String>,
    /// Validated inbound W3C parent span ID, if present.
    pub parent_id: Option<String>,
    /// Process-local start time.
    pub started: Instant,
    /// Elapsed monotonic time in the wrapped layers and handler.
    pub elapsed: Duration,
    /// Outcome at this middleware boundary.
    pub status: SpanStatus,
}

/// A bounded, nonblocking producer. The consumer owns the receiver and
/// chooses an exporter, if any.
#[derive(Clone)]
pub struct Telemetry {
    sink: SyncSender<OperationSpan>,
    dropped: Arc<AtomicU64>,
}

impl Telemetry {
    /// Returns a layer and its completed spans.
    ///
    /// # Errors
    /// Refuses zero capacity or more than [`MAX_OBSERVATION_BUFFER`] spans.
    pub fn channel(capacity: usize) -> Result<(Self, Receiver<OperationSpan>), ObservationError> {
        if !(1..=MAX_OBSERVATION_BUFFER).contains(&capacity) {
            return Err(ObservationError);
        }
        let (sink, receiver) = mpsc::sync_channel(capacity);
        Ok((
            Self {
                sink,
                dropped: Arc::default(),
            },
            receiver,
        ))
    }

    /// Number of spans discarded by this producer and its clones.
    #[must_use]
    pub fn dropped(&self) -> u64 {
        self.dropped.load(Ordering::Relaxed)
    }
}

struct Active<'a> {
    producer: &'a Telemetry,
    span: OperationSpan,
}

impl Drop for Active<'_> {
    fn drop(&mut self) {
        let span = OperationSpan {
            elapsed: self.span.started.elapsed(),
            trace_id: self.span.trace_id.take(),
            parent_id: self.span.parent_id.take(),
            ..self.span
        };
        if self.producer.sink.try_send(span).is_err() {
            self.producer.dropped.fetch_add(1, Ordering::Relaxed);
        }
    }
}

impl Layer for Telemetry {
    fn handle(&self, next: Next<'_>) -> Outcome {
        let context = next.context();
        let parent = context
            .request_context()
            .and_then(|c| c.trace_context().traceparent());
        let operation = match next.request() {
            Request::Tool(_) => "tools/call",
            Request::Prompt(_) => "prompts/get",
            Request::Completion(_) => "completion/complete",
            Request::Task(_) => "tasks",
            Request::Resource(_) => "resources/read",
            Request::Method { method, .. } if method == "resources/read" => "resources/read",
            Request::Method { method, .. } if method == "resources/directory/read" => {
                "resources/directory/read"
            }
            Request::Method { .. } => "extension",
            Request::Notification { .. } => "notification",
        };
        let mut active = Active {
            producer: self,
            span: OperationSpan {
                operation,
                observation_ids: context.observation_ids(),
                trace_id: parent.and_then(|s| s.get(3..35)).map(str::to_owned),
                parent_id: parent.and_then(|s| s.get(36..52)).map(str::to_owned),
                started: Instant::now(),
                elapsed: Duration::ZERO,
                status: SpanStatus::Panicked,
            },
        };
        let result = next.run();
        active.span.status = match &result {
            _ if context.check().is_err() => SpanStatus::Interrupted,
            Outcome::Tool(tool) if tool.is_error => SpanStatus::Failed,
            Outcome::Method(Err(_)) | Outcome::Task(Err(_)) | Outcome::ResourceNotFound(_) => {
                SpanStatus::Failed
            }
            Outcome::InputRequired(_)
            | Outcome::PendingInput(_)
            | Outcome::Confirm(_)
            | Outcome::Elicit(_) => SpanStatus::Waiting,
            _ => SpanStatus::Returned,
        };
        result
    }
}
