//! Browser, desktop, mobile, terminal and program automation drivers.
//! Use the same element descriptions for web content and native accessibility trees.
pub use canonic_driver_kit_core::{
    MAX_REPLY, MAX_TIMEOUT, browser as browser_core, browser_reference, browser_target, element,
    error, grants, hex, input, keyboard, locator, page, presentation, target,
};

#[cfg(feature = "android")]
pub use canonic_driver_kit_android as android;
#[cfg(feature = "browser")]
pub use canonic_driver_kit_browser as browser;
#[cfg(feature = "browser-wire")]
pub use canonic_driver_kit_browser_wire as browser_wire;
#[cfg(feature = "control")]
pub use canonic_driver_kit_control as control;
#[cfg(feature = "desktop")]
pub use canonic_driver_kit_desktop as desktop;
#[cfg(feature = "device")]
pub use canonic_driver_kit_device::{batch, capability, device, lifecycle, ui};
#[cfg(feature = "host")]
pub use canonic_driver_kit_host as host;
#[cfg(feature = "http")]
pub use canonic_driver_kit_http as http;
#[cfg(feature = "ios")]
pub use canonic_driver_kit_ios as ios;
#[cfg(feature = "media")]
pub use canonic_driver_kit_media as media;
#[cfg(feature = "native")]
pub use canonic_driver_kit_native as native;
#[cfg(feature = "program")]
pub use canonic_driver_kit_program as program;
