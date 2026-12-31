//! Private media framing, image capture/settling, playback probes and feed/viewer transport.
pub use canonic_driver_kit_core::{error, grants, target as targets};
#[cfg(windows)]
pub use canonic_driver_kit_host::windows_ipc;
pub use canonic_driver_kit_host::{artifacts, schema};
pub mod capture;
pub mod media;
pub mod playback;
pub use media::{Frame, Media, Preview};

mod recording;
pub use recording::Recording;
