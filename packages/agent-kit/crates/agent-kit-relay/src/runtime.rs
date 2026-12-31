//! Coding agent execution. Use `Agent` for an owned Unix process, or
//! [`drive`] with a [`Transport`] to keep an existing supervisor.
mod driver;
pub mod recovery;
pub use crate::terminal::input::{Input, MESSAGE_BYTES, NotReady, QUIET};
pub use driver::{Frames, Transport, drive, send};
#[cfg(unix)]
mod local;
pub use crate::relay::{AcpConfig, Error, Integration, Result};
pub use crate::terminal::Provider;
#[cfg(unix)]
pub use local::{Agent, CommandTask, Continuation, Run, RunResult, Terminal};

#[cfg(unix)]
use crate::acp::terminal::{Exit, Job};

#[cfg(unix)]
impl Job for crate::runtime::CommandTask {
    fn poll(&mut self, emit: &mut dyn FnMut(&[u8])) -> Result<Option<Exit>> {
        use std::os::unix::process::ExitStatusExt;
        Ok(Self::poll(self, emit)?.map(|status| Exit {
            exit_code: status.code().and_then(|n| u32::try_from(n).ok()),
            signal: status.signal().map(|n| {
                nix::sys::signal::Signal::try_from(n)
                    .map_or_else(|_| n.to_string(), |sig| sig.as_str().to_owned())
            }),
        }))
    }

    fn kill(&mut self) -> Result<()> {
        Self::kill(self)
    }
}
