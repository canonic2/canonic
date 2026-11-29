//! Loopback servers shared by MCP session tests.

// Tests use different subsets of each fixture's controls.
#[allow(dead_code, reason = "each test uses only part of a fixture's controls")]
pub(crate) mod authorization;
#[allow(dead_code, reason = "each test uses only part of a fixture's controls")]
pub(crate) mod mcp_server;
