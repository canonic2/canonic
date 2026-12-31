//! Claude Code conversation, task and transcript adapters.
pub use canonic_agent_kit_registration::claude::*;
#[cfg(feature = "relay")]
pub mod context;
#[cfg(feature = "relay")]
pub mod fork;
#[cfg(feature = "relay")]
pub mod goals;
#[cfg(feature = "relay")]
pub mod mcp;
#[cfg(feature = "relay")]
pub mod models;
#[cfg(feature = "relay")]
pub mod rewind;
#[cfg(feature = "relay")]
pub mod steering;
#[cfg(feature = "relay")]
pub mod tasks;
#[cfg(all(feature = "control", unix))]
pub mod transcript;
