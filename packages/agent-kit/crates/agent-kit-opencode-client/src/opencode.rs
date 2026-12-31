//! Server operations, models and native tool contracts for `OpenCode`.
use canonic_agent_kit_opencode_config::opencode::encoding;
pub use canonic_agent_kit_opencode_config::opencode::{
    approval, commands, config, definitions, instructions, plugins, policy, references, roles,
    skills,
};
pub mod api;
pub mod attachments;
#[cfg(feature = "relay")]
pub mod browser;
pub mod compaction;
pub mod decision;
#[cfg(feature = "sessions")]
pub mod execution;
pub mod media;
pub mod mentions;
pub mod models;
pub mod tools;
pub mod warming;
#[cfg(feature = "relay")]
pub mod workers;
#[cfg(feature = "relay")]
pub use browser::Denial as BrowserDenial;
