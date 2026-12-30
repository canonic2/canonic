//! Route short, noninteractive generation jobs through a host-approved
//! instance. The caller supplies every model, prompt and fallback.

use super::{Format, Request, Step};
use crate::{Error, messages::MAX_BODY};
use serde::de::DeserializeOwned;
use serde_json::{Map, Value};
use tokio::time::{Instant, timeout_at};

/// A capability assertion by the host. Only declare read-only access
/// when the host can enforce it in the selected checkout.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Runner {
    Api(Format),
    Agent,
    ReadOnlyAgent,
}

/// The minimum access needed by a job.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Requirement {
    Text,
    ReadOnlyCheckout,
}

/// An instance-specific selection. Options belong only to this model.
#[derive(Clone, Copy)]
pub struct Choice<'a> {
    pub instance: &'a str,
    pub model: &'a str,
    pub options: Option<&'a Value>,
    pub runner: Runner,
}

impl Choice<'_> {
    /// Build a direct request without tools or additional instructions.
    /// Use the selected instance to resolve the approved endpoint and key.
    ///
    /// # Errors
    /// Rejects agent routes, malformed input and conflicting native options.
    pub fn request(
        self,
        system: Option<&str>,
        prompt: &str,
        max_output: u32,
    ) -> Result<Request, Error> {
        let Runner::Api(format) = self.runner else {
            return Err(Error::Configuration);
        };
        if self.instance.trim().is_empty() {
            return Err(Error::Configuration);
        }
        let options = self
            .options
            .cloned()
            .unwrap_or_else(|| Value::Object(Map::new()));
        let request = Request::new(format, self.model, system, prompt, max_output, &[])?;
        Ok(request.with_options(options)?.without_tools())
    }
}

/// Try the given order until the host admits one instance. Return `Ok(None)`
/// from `admit` only when fallback is permitted. A permit can own a provider
/// update guard. Move it into the run and retain it through completion.
/// No fallback occurs after dispatch, an admission error or a timeout.
///
/// The optional absolute deadline covers admission and execution. It requires
/// a Tokio timer. Callbacks must yield and be cancellation-safe. This helper
/// is for unattended work only, never a wait for a human decision.
///
/// # Errors
/// Rejects invalid selections and missing eligible routes. Propagates host
/// failures and reports expiration as [`Error::Timeout`].
pub async fn run<'a, P, T>(
    choices: &[Choice<'a>],
    requirement: Requirement,
    deadline: Option<Instant>,
    mut admit: impl AsyncFnMut(Choice<'a>) -> Result<Option<P>, Error>,
    generate: impl AsyncFnOnce(Choice<'a>, P) -> Result<T, Error>,
) -> Result<(Choice<'a>, T), Error> {
    let check_time = || {
        if deadline.is_some_and(|end| Instant::now() >= end) {
            return Err(Error::Timeout);
        }
        Ok(())
    };
    let job = async {
        for &choice in choices {
            check_time()?;
            if choice.instance.trim().is_empty() || choice.model.trim().is_empty() {
                return Err(Error::Configuration);
            }
            if requirement == Requirement::ReadOnlyCheckout
                && choice.runner != Runner::ReadOnlyAgent
            {
                continue;
            }
            let permit = admit(choice).await?;
            check_time()?;
            if let Some(permit) = permit {
                let result = generate(choice, permit).await?;
                check_time()?;
                return Ok((choice, result));
            }
        }
        Err(Error::Configuration)
    };
    match deadline {
        Some(end) => timeout_at(end, job).await.map_err(|_| Error::Timeout)?,
        None => job.await,
    }
}

/// Choose whether surrounding prose is acceptable for this job.
#[derive(Clone, Copy)]
pub enum Output {
    Json,
    FirstObject,
}

impl Output {
    /// Decode a completed agent response into the application's result type.
    ///
    /// # Errors
    /// Rejects oversized replies, invalid JSON and type mismatches. In
    /// `FirstObject` mode the first opening brace begins the only candidate.
    pub fn decode<T: DeserializeOwned>(self, text: &str) -> Result<T, Error> {
        if text.len() > MAX_BODY {
            return Err(Error::Limit);
        }
        match self {
            Self::Json => serde_json::from_str(text).map_err(|_| Error::Response),
            Self::FirstObject => {
                let start = text.find('{').ok_or(Error::Response)?;
                serde_json::Deserializer::from_str(&text[start..])
                    .into_iter()
                    .next()
                    .ok_or(Error::Response)?
                    .map_err(|_| Error::Response)
            }
        }
    }

    /// Decode direct model output, leaving native usage available on the step.
    ///
    /// # Errors
    /// Requires a normal terminal response without outstanding tool calls,
    /// followed by successful [`Self::decode`].
    pub fn decode_step<T: DeserializeOwned>(self, step: &Step) -> Result<T, Error> {
        let expected = match step.request.format {
            Format::Messages => "end_turn",
            Format::ChatCompletions => "stop",
            Format::Responses => "completed",
            Format::GenerateContent => "STOP",
        };
        if step.stop.as_deref() != Some(expected) || !step.calls().is_empty() {
            return Err(Error::Response);
        }
        self.decode(&step.text)
    }
}
