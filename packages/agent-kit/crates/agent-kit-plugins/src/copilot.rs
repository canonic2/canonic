//! Native sessions with a host-owned Copilot SDK client.
//!
//! Keep SDK and ACP session identifiers in separate namespaces. The
//! host supplies the runtime, account, options and permission handlers.

/// Node ES module exporting `open(client, selection)` for a trusted
/// `@microsoft/copilot-sdk` client. The host owns client startup and shutdown.
pub const SDK_MODULE: &str = include_str!("copilot/connection.mjs");
