//! Android command, input, capture, playback, network and package drivers.
pub use canonic_driver_kit_core::{error, hex};
pub use canonic_driver_kit_device::ui;
pub use canonic_driver_kit_host::{artifacts, lease, process, schema};

// The macOS decoder calls the shared bridge directly, so standalone adapter
// binaries must carry its link metadata without relying on product siblings.
#[cfg(target_os = "macos")]
use canonic_driver_kit_native as _;

pub mod android;
pub mod network;
pub mod playback;
pub use android::{Android, Device};

pub const ANDROID_HELPER: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/classes.dex"));
