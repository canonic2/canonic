//! Browser and mobile device drivers for a host's authorized transports.
//! Use the same element descriptions for web content and native accessibility trees.
/// Maximum duration accepted from the host for one driver request.
const MAX_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(86_400);

pub mod browser;
pub mod browser_reference;
pub mod command;
pub mod device;
pub mod element;
pub mod error;
pub mod locator;
pub mod ui;
