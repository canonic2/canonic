//! Coding agent execution. Use `Agent` for an owned Unix process, or
//! [`drive`] with a [`Transport`] to keep an existing supervisor.
mod driver;
pub mod recovery;
pub use driver::{Frames, Transport, drive, send};
mod input;
pub use input::{Input, MESSAGE_BYTES, NotReady, QUIET};
#[cfg(unix)]
mod local;
pub use crate::relay::{AcpConfig, Error, Integration, Result};
pub use crate::terminal::Provider;
#[cfg(unix)]
pub use local::{Agent, CommandTask, Continuation, Run, RunResult, Terminal};
