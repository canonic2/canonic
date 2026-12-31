//! Claude Code session, task and transcript adapters.
#[cfg(feature = "relay")]
use canonic_agent_kit_dispatch::dispatch;
#[cfg(feature = "relay")]
use canonic_agent_kit_files::{Error, Result, storage};
#[cfg(feature = "relay")]
use canonic_agent_kit_protocol as relay;
#[cfg(all(feature = "control", unix))]
use canonic_agent_kit_registration::events;
#[cfg(all(feature = "sessions", feature = "relay"))]
use canonic_agent_kit_sessions as sessions;
#[cfg(all(feature = "control", unix))]
use canonic_agent_kit_usage::usage;
pub mod claude;
