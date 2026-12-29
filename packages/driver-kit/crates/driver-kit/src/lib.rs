//! Browser, desktop and mobile drivers for a host's authorized transports.
//! Use the same element descriptions for web content and native accessibility trees.
pub use canonic_driver_kit_browser as browser;
pub use canonic_driver_kit_core::{browser_reference, command, element, error, locator};
pub use canonic_driver_kit_desktop as desktop;
pub use canonic_driver_kit_device::{batch, capability, device, lifecycle, ui};
