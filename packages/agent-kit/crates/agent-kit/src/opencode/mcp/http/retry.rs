//! A host may repeat a read after a temporary connection failure or HTTP refusal.
//! Never replay a question, continuation, tool, prompt or open stream.
use super::{Delivery, Duration, Failure, Host, Http, Instant, Mode, Response, Value, remaining};

/// A proposed retry of the same request. Only the caller can decide if
/// the operation is safe to repeat in its application.
pub struct Retry<'a> {
    pub mode: Mode,
    pub method: &'a str,
    pub params: &'a Value,
    pub directory: Option<&'a str>,
    pub server: Option<&'a str>,
    /// Only transient HTTP refusals or a confirmed unsent request.
    pub reason: Failure,
    /// One for the first retry and two for the last.
    pub number: u8,
    pub suggested: Duration,
    pub remaining: Duration,
}

impl Retry<'_> {
    /// Native retry timing for a host-approved request. HTTP 408 and 429
    /// during version negotiation do not preserve a retryable HTTP error
    /// in the pinned SDK. Automatic negotiation offers legacy startup
    /// on a refused discovery probe. For a pin, only transient server
    /// errors survive version negotiation as HTTP failures.
    #[must_use]
    pub fn opencode_delay(&self) -> Option<Duration> {
        if self.method == "server/discover"
            && (self.mode != Mode::Discover
                || !matches!(self.reason, Failure::Http(500 | 502..=599)))
        {
            return None;
        }
        (self.suggested < self.remaining).then_some(self.suggested)
    }
}

// Connection issues numeric request IDs. Keep the retry namespace
// disjoint, including across a legacy SSE elicitation round trip.
pub(super) struct Correlation {
    original: u64,
    wire: Value,
}

impl Correlation {
    pub(super) fn restore(self, reply: &mut Value) -> Result<(), Failure> {
        if reply["id"] != self.wire {
            return Err(Failure::Unavailable);
        }
        reply["id"] = Value::from(self.original);
        Ok(())
    }
}

fn safe_read(frame: &Value) -> Option<&str> {
    let method = frame["method"].as_str()?;
    let params = &frame["params"];
    if params.get("inputResponses").is_some() || params.get("requestState").is_some() {
        return None;
    }
    matches!(
        method,
        "server/discover"
            | "initialize"
            | "tools/list"
            | "events/list"
            | "prompts/list"
            | "resources/list"
            | "resources/templates/list"
            | "skills/list"
            | "resources/read"
    )
    .then_some(method)
}

impl<H: Host> Http<H> {
    pub(super) fn first_post(
        &mut self,
        frame: &mut Value,
        delivery: &Delivery<'_>,
        start: Instant,
    ) -> Result<Response<H::Body>, Failure> {
        let mut result = self.post(frame, remaining(start, delivery.timeout)?);
        let Some(original) = frame["id"].as_u64() else {
            return result;
        };
        for (number, millis) in [(1, 250), (2, 1000)] {
            let Err(reason @ (Failure::NotSent | Failure::Http(408 | 429 | 500 | 502..=599))) =
                result
            else {
                break;
            };
            let Some(method) = safe_read(frame) else {
                break;
            };
            let Some(delay) = self.host.retry(Retry {
                mode: self.mode,
                method,
                params: &frame["params"],
                directory: delivery.directory,
                server: delivery.server,
                reason,
                number,
                suggested: Duration::from_millis(millis),
                remaining: remaining(start, delivery.timeout)?,
            }) else {
                break;
            };
            if delay >= remaining(start, delivery.timeout)? {
                return Err(Failure::Timeout);
            }
            if !delay.is_zero() {
                std::thread::sleep(delay);
            }
            let wire = Value::String(format!("retry:{original}:{number}"));
            frame["id"] = wire.clone();
            self.retried = Some(Correlation { original, wire });
            result = self.post(frame, remaining(start, delivery.timeout)?);
        }
        result
    }
}
