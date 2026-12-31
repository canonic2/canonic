//! `OpenCode` CLI, SDK and provider integrations.
#[cfg(feature = "relay")]
use canonic_agent_kit_acp::acp;
#[cfg(feature = "relay")]
use canonic_agent_kit_claude::claude;
#[cfg(any(unix, feature = "relay"))]
use canonic_agent_kit_files::storage;
#[cfg(feature = "relay")]
use canonic_agent_kit_files::{Format, document};
#[cfg(feature = "relay")]
use canonic_agent_kit_mcp::mcp;
#[cfg(feature = "relay")]
use canonic_agent_kit_protocol as relay;
#[cfg(feature = "relay")]
use canonic_agent_kit_registration::entries;
#[cfg(feature = "sessions")]
use canonic_agent_kit_sessions as sessions;
pub mod opencode;
