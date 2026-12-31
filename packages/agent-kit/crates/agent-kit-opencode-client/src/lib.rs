//! `OpenCode` server contracts, model resolution and tool operations.
#[cfg(feature = "relay")]
use canonic_agent_kit_dispatch::dispatch;
use canonic_agent_kit_files::{Error, document, storage};
#[cfg(feature = "relay")]
use canonic_agent_kit_mcp::mcp;
#[cfg(feature = "relay")]
use canonic_agent_kit_protocol as relay;
#[cfg(feature = "sessions")]
use canonic_agent_kit_sessions as sessions;
pub mod opencode;
