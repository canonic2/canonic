//! Input authority and same-user viewer channels. Validation stays with the composing application.
pub use canonic_testrun_foundation::{artifacts, error, grants, ui};
#[cfg(windows)]
pub use canonic_testrun_host::windows_ipc;
pub mod control;
