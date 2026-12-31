//! Input authority and same-user viewer channels. Validation stays with the composing application.
pub use canonic_driver_kit_core::{error, grants};
pub use canonic_driver_kit_device::ui;
pub use canonic_driver_kit_host::artifacts;
#[cfg(windows)]
pub use canonic_driver_kit_host::windows_ipc;
pub mod control;
pub use control::{Authority, Credential, Owner};
