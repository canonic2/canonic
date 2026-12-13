//! Android command, input, capture and package adapters.
pub use canonic_testrun_foundation::{error, hex, lease, ui};
pub use canonic_testrun_host::process;

// The macOS decoder calls the shared bridge directly, so standalone adapter
// binaries must carry its link metadata without relying on product siblings.
#[cfg(target_os = "macos")]
use canonic_testrun_native as _;
pub mod android;
pub mod network;
pub const ANDROID_HELPER: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/classes.dex"));
