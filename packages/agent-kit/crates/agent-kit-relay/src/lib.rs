//! Foreground turns, process supervision and connected control.
#[cfg(feature = "relay")]
use canonic_agent_kit_acp::acp;
#[cfg(any(feature = "relay", all(feature = "control", unix)))]
use canonic_agent_kit_codex::codex;
#[cfg(all(feature = "runtime", unix))]
use canonic_agent_kit_registration::claude;
#[cfg(any(feature = "relay", all(feature = "control", target_os = "macos")))]
use canonic_agent_kit_registration::terminal;
#[cfg(any(feature = "relay", all(feature = "control", target_os = "macos")))]
use canonic_agent_kit_usage::usage;
#[cfg(feature = "control")]
pub mod control;
#[cfg(feature = "relay")]
pub mod relay;
#[cfg(feature = "runtime")]
pub mod runtime;
