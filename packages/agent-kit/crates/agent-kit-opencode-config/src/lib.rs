//! Layered settings, asset resolution and policy for `OpenCode`.
use canonic_agent_kit_files::{document, storage};
#[cfg(feature = "relay")]
use canonic_agent_kit_mcp::mcp;
#[cfg(feature = "sessions")]
use canonic_agent_kit_sessions as sessions;
pub mod opencode;
