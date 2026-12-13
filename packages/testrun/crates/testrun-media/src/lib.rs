//! Private media framing, grants and feed/viewer transport, independent of target adapters.
pub use canonic_testrun_foundation::{artifacts, error, grants};
#[cfg(windows)]
pub use canonic_testrun_host::windows_ipc;
pub mod media;
