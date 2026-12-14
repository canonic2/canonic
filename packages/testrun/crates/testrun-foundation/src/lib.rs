//! Shared Testrun errors and host primitives. No product orchestration.
pub mod artifacts;
pub mod error;
pub mod hex;
pub mod lease;
pub mod tls;

pub mod pagination;
pub mod ui;
/// Maximum serialized MCP result, shared by producers and transport.
pub const MAX_REPLY: usize = 64 * 1024 * 1024;

pub mod browser_target;

pub mod presentation;

pub mod grants;

pub mod catalog;
pub mod schema;

pub mod keyboard;
pub mod target;

pub mod browser_reference;
