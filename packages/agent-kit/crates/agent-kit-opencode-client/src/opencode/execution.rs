//! Drive one admitted input with application-owned transport, review and tools.
//! Dropping any stage stops admission. Reconcile in-flight effects separately.
mod batch;
mod context;
mod verification;

pub use batch::{Batch, Pending, Ticket, Work};
pub use context::{Admission, Input};
pub use verification::{Candidate, Checkpoint, Outcome, Schedule, Timing, Verdict};

use super::compaction::{self, Binding};
use super::roles::{Allowance, Role, Step as Mode};
use crate::sessions::inference::{Call, Request, Step, Stream};
use serde_json::Value;

/// Failures never include model content, arguments or private host errors.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum Error {
    #[error("invalid or exhausted model step")]
    Limit,
    #[error("model turn reached its deadline")]
    Expired,
    #[error("model transport failed")]
    Transport,
    #[error("invalid provider response")]
    Response,
    #[error("tool review declined")]
    Declined,
    #[error("tool result is uncertain")]
    Unconfirmed,
    #[error("a result does not belong to this batch")]
    Stale,
    #[error("failed to prepare the next model request")]
    Request,
    #[error("invalid conversation context")]
    Context,
    #[error(transparent)]
    Compaction(#[from] compaction::Error),
}

/// The provider's exact response, including stop reason and usage. A text
/// response can still be truncated. The host decides when it is complete.
pub enum Stop {
    Provider(Step),
    /// At least one call belongs to a downstream client. No calls ran.
    Client(Step),
}

/// A whole, validated response. Only the second variant permits local tools.
pub enum Next {
    Stop(Stop),
    Review(Batch),
}

struct Reservation {
    allowance: Allowance,
    mode: Mode,
}

impl Reservation {
    fn new(mut allowance: Allowance) -> Result<Self, Error> {
        let mode = allowance.reserve().map_err(|_| Error::Limit)?;
        Ok(Self { allowance, mode })
    }

    fn bind(self, request: Request) -> Result<Generation, Error> {
        let request = match self.mode {
            Mode::Tools => request,
            Mode::FinalText => request.without_tools(),
        };
        if serde_json::to_vec(request.body())
            .map_err(|_| Error::Request)?
            .len()
            > crate::sessions::messages::MAX_BODY
        {
            return Err(Error::Request);
        }
        Ok(Generation {
            reservation: self,
            request,
            identity: None,
        })
    }
}

impl Checkpoint {
    fn into_next(self) -> Next {
        match self {
            Self::Candidate(answer) => Next::Stop(Stop::Provider(answer.into_step())),
            Self::Client(step) => Next::Stop(Stop::Client(step)),
            Self::Review(batch) => Next::Review(batch),
        }
    }
}

/// One model reservation, including retries of the exact request. Inspect
/// the request and authorize the transport before each attempt.
pub struct Generation {
    reservation: Reservation,
    request: Request,
    identity: Option<Box<(String, Binding)>>,
}

impl Generation {
    /// Start a newly admitted user turn. Use the continuation returned by
    /// the batch for tool results, never start a new turn for those.
    ///
    /// # Errors
    /// Refuses a role with no remaining steps.
    pub fn start(role: &Role<'_>, request: Request) -> Result<Self, Error> {
        Reservation::new(role.allowance())?.bind(request)
    }

    #[must_use]
    pub fn mode(&self) -> Mode {
        self.reservation.mode
    }

    #[must_use]
    pub fn request(&self) -> &Request {
        &self.request
    }

    /// # Errors
    /// Rejects invalid, incomplete or unauthorized function calls.
    pub fn receive(self, bytes: &[u8]) -> Result<Next, Error> {
        self.receive_for_review(bytes).map(Checkpoint::into_next)
    }

    /// Keep the original allowance available for verification feedback.
    ///
    /// # Errors
    /// Rejects invalid provider responses as [`Self::receive`] does.
    pub fn receive_for_review(self, bytes: &[u8]) -> Result<Checkpoint, Error> {
        let step = self.request.receive(bytes).map_err(|_| Error::Response)?;
        Ok(self.reservation.checkpoint(step))
    }

    #[must_use]
    pub fn stream(self) -> Streaming {
        Streaming {
            reservation: self.reservation,
            stream: Some(self.request.stream()),
        }
    }

    /// Drive a synchronous turn. Review every call before executing the
    /// first. Bind validated arguments to the permit returned by review.
    /// Inspect each private step in `observe` before dispatch. Returning an
    /// error cancels the turn without retrying any side effect.
    ///
    /// # Errors
    /// Stops at transport, response, authorization or execution failure.
    /// Persist effect receipts inside the handler before returning success.
    pub fn run<H>(
        self,
        mut send: impl FnMut(Mode, &Request) -> Result<Vec<u8>, Error>,
        observe: impl FnMut(&Step) -> Result<(), Error>,
        review: impl FnMut(&Call) -> Result<H, Error>,
        execute: impl FnMut(H) -> Result<String, Error>,
    ) -> Result<Stop, Error> {
        self.run_verified(
            &mut Schedule::default(),
            |_, mode, request| send(mode, request),
            observe,
            review,
            execute,
            |_| Ok(Verdict::<()>::Stop),
        )
        .map(|outcome| outcome.stop)
    }
}

/// Deltas are private observations, never tool approvals. A failed stream
/// is terminal even when a valid earlier frame contained a complete call.
pub struct Streaming {
    reservation: Reservation,
    stream: Option<Stream>,
}

impl Streaming {
    #[must_use]
    pub fn body(&self) -> Option<Value> {
        self.stream.as_ref().map(Stream::body)
    }

    /// # Errors
    /// Discards the generation on any framing or provider error.
    pub fn feed(&mut self, bytes: &[u8], observe: impl FnMut(&Value)) -> Result<(), Error> {
        let stream = self.stream.as_mut().ok_or(Error::Response)?;
        if stream.feed(bytes, observe).is_err() {
            self.stream = None;
            return Err(Error::Response);
        }
        Ok(())
    }

    /// # Errors
    /// Refuses incomplete, failed or invalid provider responses.
    pub fn finish(self) -> Result<Next, Error> {
        self.finish_for_review().map(Checkpoint::into_next)
    }

    /// Retain the allowance for a verifier after a complete native stream.
    ///
    /// # Errors
    /// Refuses incomplete, failed or invalid provider responses.
    pub fn finish_for_review(self) -> Result<Checkpoint, Error> {
        let step = self
            .stream
            .ok_or(Error::Response)?
            .finish()
            .map_err(|_| Error::Response)?;
        Ok(self.reservation.checkpoint(step))
    }
}
