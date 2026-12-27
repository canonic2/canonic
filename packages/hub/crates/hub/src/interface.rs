//! Hub's front door: command-line arguments, dispatch helpers, human output,
//! the MCP server and process-wide tracing.
pub(crate) mod batch;
pub mod cli;
pub(crate) mod console;
pub(crate) use canonic_hub_foundation::hash;
pub(crate) mod hook_approval;
pub(crate) mod http1;
#[cfg(any(unix, windows))]
pub(crate) mod mcp;
pub(crate) mod output;
pub(crate) mod secret_approval;
pub(crate) mod trace;
