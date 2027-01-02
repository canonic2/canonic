//! Driver selectors, errors, references and shared platform types.
#[cfg(feature = "browser")]
pub use canonic_driver_kit_browser_contracts::{browser, input, page};
pub use canonic_driver_kit_selectors::{browser_reference, element, locator};

pub mod browser_target;
pub mod error;
pub mod grants;
pub mod hex;
pub mod keyboard;
pub mod motion;
pub mod mouse;
pub mod presentation;
pub mod target;
pub mod video;

/// Maximum duration accepted from the host for one driver request.
pub const MAX_TIMEOUT: std::time::Duration = std::time::Duration::from_hours(24);
/// Maximum serialized reply payload size, shared by producers and transport.
pub const MAX_REPLY: usize = 64 * 1024 * 1024;
