//! Bind typed host requests to the lifetime and ownership of the caller.
use super::model::{HostInfo, Observation};
use crate::workspaces::{Error, Result};
pub(crate) use canonic_agent_kit::control::{FailureEvidence, Request};
use serde_json::{Value, json};
pub(crate) type Reply = canonic_agent_kit::control::Reply<Observation>;

#[cfg(unix)]
pub(crate) fn host_error(cause: canonic_agent_kit::control::Error) -> Error {
    let error = Error::new(cause.code, cause.message);
    if let Some(evidence) = cause.evidence {
        definite_failure(error, evidence)
    } else {
        error
    }
}
/// The real protocol adapter and deterministic peers share this I/O boundary.
/// Errors after possible transmission are uncertain unless this boundary
/// supplies evidence of no send or a correlated explicit rejection.
pub(crate) trait Backend {
    fn info(&self) -> &HostInfo;
    fn request(&mut self, request: Request) -> Result<Reply>;
    /// A read-only host preview of every thread an archive would affect.
    /// Adapters without evidence of the cascade must refuse before any effect.
    fn archive_preview(&mut self, _: &str) -> Result<Vec<String>> {
        Err(Error::new(
            "agent_capability",
            "this adapter cannot preview archive effects; use the host UI",
        ))
    }
}

pub(crate) fn definite_failure(mut error: Error, evidence: FailureEvidence) -> Error {
    error
        .context
        .insert("host_request_outcome".into(), json!(evidence));
    error
}

pub(crate) fn is_definite_failure(error: &Error) -> bool {
    matches!(
        error
            .context
            .get("host_request_outcome")
            .and_then(Value::as_str),
        Some("not_sent" | "rejected")
    )
}

/// The caller owns future sends, not work the host already acknowledged.
pub(crate) struct Owned<'a> {
    pub(crate) backend: &'a mut dyn Backend,
    pub(crate) connected: &'a dyn Fn() -> bool,
}

impl Backend for Owned<'_> {
    fn info(&self) -> &HostInfo {
        self.backend.info()
    }
    fn request(&mut self, request: Request) -> Result<Reply> {
        if !(self.connected)() {
            return Err(definite_failure(
                Error::new(
                    "agent_cancelled",
                    "caller disconnected before the next host request",
                ),
                FailureEvidence::NotSent,
            ));
        }
        self.backend.request(request)
    }
    fn archive_preview(&mut self, thread: &str) -> Result<Vec<String>> {
        if !(self.connected)() {
            return Err(Error::new(
                "agent_cancelled",
                "caller disconnected before archive preview",
            ));
        }
        self.backend.archive_preview(thread)
    }
}
