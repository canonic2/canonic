//! Convert trusted SDK causes into session diagnostics. These values
//! can contain private prose and response bodies. There is no automatic
//! publication, retry or change to the selected account or model.
use serde_json::{Value, json};
mod provider;
mod retry;
pub use provider::{Provider, Trace, spend_limit};
pub use retry::retry_after_ms;

/// Private diagnostic. Review the message and body independently.
#[derive(Clone)]
pub struct Diagnostic {
    pub category: &'static str,
    pub message: String,
    pub status: Option<u16>,
    pub retry_after_ms: Option<u64>,
    pub body: Option<String>,
}

/// The host maps concrete errors here. Only recognized machine errors
/// can override a local wrapper's message through nested causes.
pub enum Cause<'a> {
    Machine(&'a str),
    File {
        message: &'a str,
        source: Option<&'a Self>,
    },
    Process {
        message: &'a str,
        source: Option<&'a Self>,
    },
    Platform {
        message: &'a str,
        source: Option<&'a Self>,
    },
    Resolved(&'a Diagnostic),
}

impl Cause<'_> {
    fn machine(&self) -> Option<&str> {
        let mut layer = self;
        loop {
            match layer {
                Self::Machine(text) => return Some(text),
                Self::File { source, .. }
                | Self::Process { source, .. }
                | Self::Platform { source, .. } => layer = (*source)?,
                Self::Resolved(_) => return None,
            }
        }
    }
}

#[derive(Clone, Copy)]
pub enum Origin {
    Permission,
    UnsupportedCompaction,
    MissingModel,
    UnavailableVariant,
    InvalidProvider,
    Authorization,
    Tool,
    Other,
}

impl Diagnostic {
    #[must_use]
    pub fn new(origin: Origin, message: &str) -> Self {
        let category = match origin {
            Origin::Permission => "permission.rejected",
            Origin::UnsupportedCompaction => "provider.unsupported-operation",
            Origin::MissingModel | Origin::UnavailableVariant | Origin::InvalidProvider => {
                "provider.no-route"
            }
            Origin::Authorization => "provider.auth",
            Origin::Tool => "tool.execution",
            Origin::Other => "unknown",
        };
        Self {
            category,
            message: message.into(),
            status: None,
            retry_after_ms: None,
            body: None,
        }
    }

    /// Resolve a tool error. The message is private even when a machine
    /// supplies it. Preserve any typed inner response and retry metadata.
    #[must_use]
    pub fn tool(summary: &str, cause: Option<&Cause<'_>>) -> Self {
        let Some(cause) = cause else {
            return Self::new(Origin::Tool, summary);
        };
        if let Some(message) = cause.machine() {
            return Self::new(Origin::Tool, message);
        }
        let mut diagnostic = match cause {
            Cause::Resolved(value) => (*value).clone(),
            Cause::File { message, .. } => {
                let mut report = Self::new(Origin::Tool, summary);
                if !message.is_empty() {
                    report.message.push_str(": ");
                    report.message.push_str(message);
                }
                return report;
            }
            Cause::Process { message, .. }
            | Cause::Platform { message, .. }
            | Cause::Machine(message) => Self::new(Origin::Other, message),
        };
        if diagnostic.message.is_empty() {
            diagnostic.category = "tool.execution";
            summary.clone_into(&mut diagnostic.message);
        }
        diagnostic
    }

    /// Add a caller-supplied note to a private report.
    #[must_use]
    pub fn with_note(mut self, note: &str) -> Self {
        self.message = format!("{note}\n\n{}", self.message);
        self
    }

    /// Render only the host-selected text and optional response body.
    /// Omit the latter unless separately approved for this recipient.
    #[must_use]
    pub fn render(&self, message: &str, body: Option<&str>) -> Value {
        let mut wire = json!({"type":self.category,"message":message});
        if let Some(code) = self.status {
            wire["status"] = code.into();
        }
        if let Some(ms) = self.retry_after_ms {
            wire["retryAfterMs"] = ms.into();
        }
        if let Some(text) = body {
            wire["response"] = json!({"body":text});
        }
        wire
    }
}
