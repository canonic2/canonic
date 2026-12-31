//! Driver selectors, errors, references and shared platform types.
pub mod browser;
pub mod browser_reference;
pub mod browser_target;
pub mod element;
pub mod error;
pub mod grants;
pub mod hex;
pub mod input;
pub mod keyboard;
pub mod locator;
pub mod page;
pub mod presentation;
pub mod target;

/// Maximum duration accepted from the host for one driver request.
pub const MAX_TIMEOUT: std::time::Duration = std::time::Duration::from_hours(24);
/// Maximum serialized reply payload size, shared by producers and transport.
pub const MAX_REPLY: usize = 64 * 1024 * 1024;
