//! MCP client connections, tool catalogs and event subscriptions.
use canonic_agent_kit_files::{document, storage};
use canonic_agent_kit_protocol as relay;
#[cfg(feature = "sessions")]
use canonic_agent_kit_sessions as sessions;
pub mod mcp;
