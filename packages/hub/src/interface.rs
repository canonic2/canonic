//! Hub's front door: command-line arguments, dispatch helpers, human output,
//! the MCP server and process-wide tracing.
pub mod cli;
pub(crate) mod console;
pub(crate) mod hash;
pub(crate) mod http1;
#[cfg(any(unix, windows))]
pub(crate) mod mcp;
pub(crate) mod output;
pub(crate) mod secret_approval;
pub(crate) mod trace;
