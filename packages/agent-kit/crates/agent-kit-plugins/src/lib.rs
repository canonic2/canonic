//! Native SDK bridges and application-hosted plugin execution.
#[cfg(all(feature = "opencode", feature = "sessions"))]
use canonic_agent_kit_opencode_client::opencode;
#[cfg(feature = "sessions")]
use canonic_agent_kit_sessions as sessions;
pub mod copilot;
pub mod cursor;
pub mod muse;
#[cfg(feature = "sessions")]
pub mod plugin;
