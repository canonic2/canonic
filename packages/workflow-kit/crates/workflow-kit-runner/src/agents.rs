//! One tool-free Agent Kit conversation per workflow step.

use canonic_agent_kit_sessions::{ClaudeCode, Error};
use canonic_workflow_kit_engine::{
    Completion, FailureKind,
    agent::{Exchange, Reply},
};
use std::sync::Arc;
use tokio::{sync::watch, time::Instant};

/// The host admits the agent definition, snapshots files and selects the
/// executable, account and model. The workflow cannot select an account.
pub struct Question {
    cli: Arc<ClaudeCode>,
    model: Option<String>,
    exchange: Exchange,
}

impl Question {
    /// Use only with definitions admitted for a tool-free Claude session.
    #[must_use]
    pub fn new(cli: Arc<ClaudeCode>, model: Option<String>, exchange: Exchange) -> Self {
        Self {
            cli,
            model,
            exchange,
        }
    }

    /// Hold the initial answer and any correction within one deadline.
    /// Dropping the conversation on cancellation stops the child.
    pub async fn answer(
        self,
        deadline: Instant,
        mut cancelled: watch::Receiver<bool>,
    ) -> Completion {
        if deadline <= Instant::now() {
            return failure(&Error::Timeout);
        }
        let stopped = || Completion::Failure(FailureKind::Cancelled, "Agent cancelled".into());
        tokio::select! {
            biased;
            _ = cancelled.wait_for(|stop| *stop) => stopped(),
            () = tokio::time::sleep_until(deadline) => failure(&Error::Timeout),
            reply = self.converse(deadline) => reply.unwrap_or_else(|error| failure(&error)),
        }
    }

    async fn converse(mut self, deadline: Instant) -> Result<Completion, Error> {
        let mut chat = self
            .cli
            .open_isolated(self.exchange.instructions(), self.model.as_deref())
            .await?;
        let left = || deadline.saturating_duration_since(Instant::now());
        let mut answer = chat.ask(self.exchange.prompt(), left()).await?;
        loop {
            match self.exchange.receive(&answer) {
                Reply::Accept(value) => return Ok(Completion::Success(value)),
                Reply::Correct(correction) => answer = chat.ask(&correction, left()).await?,
                Reply::Reject(problem) => {
                    return Ok(Completion::Failure(FailureKind::Invalid, problem));
                }
            }
        }
    }
}

/// An agent without tools has no effects, so a failed request can be retried.
fn failure(error: &Error) -> Completion {
    let (kind, message) = match error {
        Error::Login => (FailureKind::Denied, "The agent is not signed in"),
        Error::Configuration | Error::Request | Error::Refused => (
            FailureKind::Denied,
            "The agent's account does not allow this request",
        ),
        Error::Process | Error::Response => (
            FailureKind::Transient,
            "The agent stopped without an answer",
        ),
        Error::Limit => (
            FailureKind::Invalid,
            "The agent's answer exceeded the size limit",
        ),
        Error::Timeout => (
            FailureKind::TimedOut,
            "The agent did not answer before the step deadline",
        ),
    };
    Completion::Failure(kind, message.into())
}
