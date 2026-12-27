//! Driver commands, selectors and types shared by browser and mobile hosts.
pub mod browser;
pub mod browser_reference;
pub mod command;
pub mod element;
pub mod error;
pub mod input;
pub mod locator;
pub mod page;

/// Maximum duration accepted from the host for one driver request.
pub const MAX_TIMEOUT: std::time::Duration = std::time::Duration::from_hours(24);
