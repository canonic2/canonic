//! Optional agent bindings in a Code Mode script. Each invocation
//! owns one backend scope, including any host-created background work.
use super::{Cancel, Error, Instant};
use crate::opencode::workers::{Operation, Request};
use serde_json::Value;

mod schedule;
pub(super) use schedule::Session;

/// Reuse the ID within this invocation to correlate the same child,
/// including a caller-authored reminder. A retry requires an independent
/// decision about disclosing context or repeating effects.
#[derive(Clone, Copy)]
pub struct Attempt<'a> {
    pub id: usize,
    pub request: &'a Request,
    /// Zero on the initial attempt.
    pub retry: u8,
    /// Zero on the first generation of each attempt. At most one
    /// correction for a child or two for a stateless generation.
    pub correction: u8,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Failure {
    /// Do not repeat a failed or uncertain effect.
    Failed,
    /// The application confirmed that a fresh attempt is safe.
    Retryable,
    /// A quota or rate limit blocks subsequent model calls in this script.
    Limit,
}

impl Attempt<'_> {
    /// Adapt the native stateless generation result after accounting
    /// for its usage. Select `retry` only when a new attempt is authorized.
    /// A structured answer still goes through the scheduler's validator.
    ///
    /// # Errors
    /// Discard truncated, withheld, malformed and empty free-form answers.
    /// Filtering and length stops are terminal even with retries available.
    pub fn generation(&self, result: &Value, retry: bool) -> Result<Value, Failure> {
        if self.request.operation != Operation::Llm {
            return Err(Failure::Failed);
        }
        let recoverable = if retry {
            Failure::Retryable
        } else {
            Failure::Failed
        };
        match result["finish"]["reason"].as_str() {
            Some("stop" | "tool-calls" | "unknown") => {}
            Some("error") => return Err(recoverable),
            _ => return Err(Failure::Failed),
        }
        if self.request.output.is_some() {
            return Ok(result["output"].clone());
        }
        let text = result["text"].as_str().ok_or(Failure::Failed)?;
        if text.trim().is_empty() {
            return Err(recoverable);
        }
        Ok(text.into())
    }
}

/// Use a fresh scope for each invocation. Own session admission, a
/// durable log, parent binding, cancellation and cleanup in the host.
/// Do not treat role, label, model or system options as trusted policy.
pub trait Backend {
    /// Review each generation including retries and corrections.
    fn approve(&mut self, attempt: Attempt<'_>) -> bool;

    /// Dispatch the approved batch, returning one entry per attempt in
    /// order. Independent workers can run in parallel. Honor cancellation,
    /// deadlines and the application's disclosure limits even during I/O.
    ///
    /// Return text for free-form generations and raw tool arguments for
    /// structured ones. Start returns a new child session ID. Jobs returns
    /// a reviewed array from [`crate::opencode::workers::jobs`]. Stop and
    /// close confirm with null after cleanup. Stop keeps the handle open.
    /// Each one-shot child must remain available through its corrections.
    ///
    /// # Errors
    /// Abort the script on uncertain outcomes or unrecoverable failures.
    fn dispatch(
        &mut self,
        attempts: &[Attempt<'_>],
        deadline: Instant,
        cancel: &Cancel,
    ) -> Result<Vec<Result<Value, Failure>>, Error>;

    /// Stop remaining children and jobs, including partially started work.
    /// Called on both success and error. Keep a drop guard for host panics.
    ///
    /// # Errors
    /// Reject delivery if termination could not be confirmed.
    fn finish(&mut self) -> Result<(), Error>;
}

fn parse(input: &Value) -> Option<Request> {
    let op = match input["op"].as_str()? {
        "agent" => Operation::Agent,
        "llm" => Operation::Llm,
        "start" => Operation::Start,
        "ask" => Operation::Ask,
        "jobs" => Operation::Jobs,
        "stop" => Operation::Stop,
        "close" => Operation::Close,
        _ => return None,
    };
    Request::parse(
        op,
        input["child"].as_str(),
        input["prompt"].as_str(),
        &input["options"],
    )
    .ok()
}
