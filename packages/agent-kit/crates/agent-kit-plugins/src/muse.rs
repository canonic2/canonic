//! Muse Session Protocol support using a caller-selected Node SDK.
//!
//! The host approves the SDK, transport, server process, profile and
//! workspace. Native MSP uses its own handshake and command IDs.

/// Source of the ES module exporting `connect`, `spawn`, `session` and
/// optional environment and permission presets. Load from a trusted module
/// location and supply an imported `@muse-code/sdk` namespace. Only
/// `spawn` launches a process. No installation or login is implicit.
pub const SDK_MODULE: &str = include_str!("muse/connection.mjs");
