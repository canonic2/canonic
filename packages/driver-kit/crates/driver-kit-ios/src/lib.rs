//! iOS Simulator and physical iOS device automation, HID input, media streaming,
//! playback and XCTest runner lifecycle drivers.
pub use canonic_driver_kit_core::{error, hex, keyboard};
pub use canonic_driver_kit_device::ui;
pub use canonic_driver_kit_host::{artifacts, lease, process};
pub use canonic_driver_kit_media::{capture, media, playback as media_playback};
pub use canonic_driver_kit_native as ffi;

pub mod device;
pub mod device_media;
#[cfg(target_os = "macos")]
pub mod hid;
pub mod native;
#[cfg(target_os = "macos")]
pub mod playback;
pub mod preview;
pub mod runner;
pub mod simulator;
pub mod usbmux;
pub use device::{Runner, Runners};
pub use simulator::{Source as SimulatorSource, Sources as SimulatorSources};

mod targets {
    pub use canonic_driver_kit_core::target::*;
}
