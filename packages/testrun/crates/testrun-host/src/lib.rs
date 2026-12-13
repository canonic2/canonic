//! Host records, command execution and private local IPC.
pub use canonic_testrun_foundation::{artifacts, error, hex};
pub mod archive;
#[cfg(unix)]
pub mod endpoint;
pub mod environment;
#[cfg(unix)]
pub mod local;
pub mod process;
pub mod runtime_error;
pub mod storage;

#[cfg(windows)]
pub mod windows_ipc;
