//! Optional MCP setup, negotiation and directory sharing. The embedding
//! host supplies transport, authentication, deadlines and cancellation.
#[cfg(feature = "sessions")]
pub mod http;
mod managed;
pub mod oauth;
mod plan;
mod pool;
pub mod publication;
#[cfg(feature = "sessions")]
pub mod stdio;
pub use managed::{Managed, Outcome, Setup, Trigger};
pub use plan::{Endpoint, Mode, Plan, Timeouts};
pub use pool::{Attempt, Lease, Pool, Scope};

use crate::{
    mcp::{Changes, Questions, Wire},
    relay,
};
use serde_json::Value;
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum Error {
    #[error("invalid MCP settings or connection scope")]
    Settings,
    #[error("MCP connection not approved")]
    Denied,
    #[error("MCP negotiation failed")]
    Negotiation,
    #[error("MCP peer is in use")]
    Busy,
    #[error("MCP peer has closed")]
    Closed,
    #[error("MCP delivery failed; reconcile possible effects")]
    Delivery,
    #[error(transparent)]
    Event(crate::mcp::events::Error),
}

impl Plan {
    /// Remaining model admission wait from setup start. Never extend this
    /// window on a second poll. Schedule background retries independently.
    #[must_use]
    pub fn wait(&self, started: Instant, now: Instant, cached: bool, retry: bool) -> Duration {
        if !self.current() || self.disabled || cached || retry {
            return Duration::ZERO;
        }
        Duration::from_secs(2).saturating_sub(now.saturating_duration_since(started))
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Failure {
    Timeout,
    /// An empty EOF between complete records. Delivery may be uncertain.
    EndOfStream,
    Http(u16),
    /// A temporary connection error before any request bytes were sent.
    /// Report uncertain delivery as `Unavailable` instead.
    NotSent,
    Unavailable,
}

pub struct Delivery<'a> {
    /// Absent for shared discovery. Route elicitation to the caller, even
    /// when multiple projects refer to the peer by different names.
    pub directory: Option<&'a str>,
    pub server: Option<&'a str>,
    pub timeout: Duration,
}

pub trait Channel {
    /// Exchange one bounded MCP frame. Enforce the timeout in the transport.
    /// Implement drop to close the connection and stop owned children.
    ///
    /// # Errors
    /// Classify a timeout or HTTP response only when observed. Never retry
    /// a call or include private diagnostics in errors.
    fn exchange(&mut self, delivery: Delivery<'_>, frame: Value) -> Result<Option<Value>, Failure>;

    /// Report catalog notifications observed while receiving a response.
    fn take_changes(&mut self) -> Changes {
        Changes::default()
    }

    /// Explicitly enable bounded elicitation for this channel.
    fn input_limit(&self) -> u8 {
        0
    }

    /// Return one classic answer or a complete modern answer map. Display
    /// the actual calling directory and server. Never open a URL implicitly.
    ///
    /// # Errors
    /// Stop the operation when input or delivery is unavailable.
    fn answer(&mut self, _: Delivery<'_>, _: Questions<'_>) -> Result<Value, Failure> {
        Err(Failure::Unavailable)
    }
}

pub struct Routed<W> {
    revision: Option<super::config::watch::Revision>,
    channel: W,
    refused: bool,
    local: bool,
    route: Option<(String, String)>,
    timeouts: Timeouts,
    startup: Instant,
    operation: Option<Instant>,
}

impl<W> Routed<W> {
    fn current(&self) -> bool {
        self.revision
            .as_ref()
            .is_none_or(super::config::watch::Revision::current)
    }

    fn remaining(&self) -> Duration {
        self.operation.map_or(Duration::ZERO, |start| {
            self.timeouts.execution.saturating_sub(start.elapsed())
        })
    }
}

impl<W: Channel> Wire for Routed<W> {
    fn take_changes(&mut self) -> Changes {
        self.channel.take_changes()
    }

    fn input_limit(&self) -> u8 {
        self.channel.input_limit()
    }

    fn answer(&mut self, questions: Questions<'_>) -> relay::Result<Value> {
        let timeout = self.remaining();
        let unavailable = || relay::error("mcp_input", "MCP input unavailable");
        let (server, directory) = self.route.as_ref().ok_or_else(unavailable)?;
        if !self.current() || timeout.is_zero() {
            return Err(unavailable());
        }
        self.channel
            .answer(
                Delivery {
                    directory: Some(directory),
                    server: Some(server),
                    timeout,
                },
                questions,
            )
            .map_err(|_| unavailable())
    }

    fn exchange(&mut self, frame: Value) -> relay::Result<Option<Value>> {
        if !self.current() {
            return Err(relay::error("mcp_closed", "MCP configuration retired"));
        }
        let method = frame["method"].as_str().unwrap_or_default();
        let probe = method == "server/discover";
        let opening = probe || method == "initialize";
        let timeout = match method {
            "initialize" | "notifications/initialized" | "server/discover" => {
                self.timeouts.startup.saturating_sub(self.startup.elapsed())
            }
            "tools/list"
            | "events/list"
            | "prompts/list"
            | "resources/list"
            | "resources/templates/list"
            | "skills/list" => self.timeouts.catalog,
            "" => self.remaining(),
            "tools/call" | "resources/read" | "prompts/get"
                if frame["params"].get("inputResponses").is_some() && self.operation.is_some() =>
            {
                self.remaining()
            }
            "tools/call" | "resources/read" | "prompts/get" => {
                self.operation = Some(Instant::now());
                self.timeouts.execution
            }
            _ => self.timeouts.execution,
        };
        let delivery = Delivery {
            server: self.route.as_ref().map(|(name, _)| name.as_str()),
            directory: self.route.as_ref().map(|(_, directory)| directory.as_str()),
            timeout,
        };
        let result = if timeout.is_zero() {
            Err(Failure::Timeout)
        } else {
            self.channel.exchange(delivery, frame)
        };
        result.map_err(|failure| {
            if !self.local && matches!(failure, Failure::Http(401)) {
                self.refused = true;
            }
            if opening && !self.local && matches!(failure, Failure::Http(400 | 404)) {
                relay::error("mcp_address_rejected", "MCP startup address rejected")
            } else if probe && self.local && matches!(failure, Failure::EndOfStream) {
                relay::error("mcp_probe_closed", "MCP discovery channel closed")
            } else if probe && self.local && matches!(failure, Failure::Timeout) {
                relay::error("mcp_probe_timeout", "MCP discovery timed out")
            } else if probe
                && !self.local
                && matches!(failure, Failure::Http(408 | 429 | 500..=599))
            {
                relay::error("mcp_unsupported", "MCP discovery not supported")
            } else {
                relay::error("mcp_delivery", "MCP exchange failed")
            }
        })
    }
}
