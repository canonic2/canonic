//! Local primitives for an application's tool catalog. The host chooses
//! which tools a model sees, authorizes access and publishes mutations.
#[cfg(feature = "relay")]
pub mod browser;
pub mod edit;
#[cfg(feature = "opencode-execute")]
pub mod execute;
pub mod files;
pub mod formatter;
pub mod local;
#[cfg(feature = "relay")]
pub mod mcp;
pub mod media;
pub mod question;
pub mod read;
pub mod search;
pub mod shell;
#[cfg(feature = "opencode-web")]
pub mod web;
pub mod websearch;

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum Error {
    #[error("tool backend failed")]
    Backend,
    #[error("invalid tool input")]
    Input,
    #[error("unsupported binary content")]
    Binary,
    #[error("tool budget exhausted")]
    Limit,
    #[error("tool target is not available")]
    Target,
    #[error("the selected edit is ambiguous or the file changed")]
    Conflict,
    #[error("malformed patch")]
    Patch,
    #[error("file publication interrupted, reconcile affected paths")]
    Partial,
}
