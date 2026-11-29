//! Adapts shared bundled documentation to Hub's result envelope, for the
//! `docs_*` tools and `hub docs`.

use super::envelopes;
use canonic_mcp_kit::{
    docs::{Bundle, DocsError, Documentation},
    stdio::Context,
};
use serde_json::Value;
use std::sync::LazyLock;

static GUIDES: Bundle = canonic_mcp_kit::include_docs!();
pub(super) static DOCS: LazyLock<Documentation> =
    LazyLock::new(|| Documentation::new(&GUIDES, "Hub", env!("CARGO_PKG_VERSION")));

/// Dispatch without CLI commands, confirmation or runtime resources.
pub(super) fn call(name: &str, args: &Value, context: &Context) -> Value {
    envelope(DOCS.call(name, args, &|| context.check()))
}

/// `hub docs`: the same tool call, uninterruptible, as a command result.
pub(crate) fn read(name: &str, args: &Value) -> crate::workspaces::Result<Value> {
    match DOCS.call(name, args, &|| Ok(())) {
        Some(Ok(data)) => Ok(data),
        Some(Err(error)) => Err(crate::workspaces::Error::new(
            code(&error),
            error.to_string(),
        )),
        None => Err(crate::workspaces::Error::new(
            "invocation",
            "Unknown documentation command.",
        )),
    }
}

fn code(error: &DocsError) -> &'static str {
    match error {
        DocsError::Pagination(error) => error.code(),
        DocsError::InvalidArguments(_) => "invalid_arguments",
        DocsError::NotFound { .. } => "not_found",
        DocsError::Cancelled => "cancelled",
        DocsError::Unavailable => "invocation",
    }
}

pub(super) fn envelope(result: Option<Result<Value, DocsError>>) -> Value {
    match result {
        Some(Ok(data)) => envelopes::success(2, data),
        Some(Err(error)) => envelopes::failure(2, code(&error), &error.to_string()),
        None => envelopes::failure(2, "invocation", "Unknown documentation tool."),
    }
}
