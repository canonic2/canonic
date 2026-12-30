//! Poll-driven, non-interactive local commands. Pipe stdout and stderr
//! together in write order. Do not allocate a shell or terminal implicitly.
use super::Owned;
use crate::relay::{Result, error};
use nix::fcntl::{FcntlArg, OFlag, fcntl};
use std::{
    io::{self, PipeReader, Read},
    os::unix::process::CommandExt,
    path::Path,
    process::{Command, ExitStatus, Stdio},
};

/// A local command with no interactive input. Keep polling even if a
/// caller is waiting for human input on another session. Drop to stop
/// the owned process group. A sandbox must constrain detached children.
pub struct CommandTask {
    reader: PipeReader,
    child: Owned,
    status: Option<ExitStatus>,
}

fn failure() -> crate::relay::Error {
    error("command_task", "Local command execution failed")
}

impl CommandTask {
    /// Run exactly the host's approved command in its own process group.
    /// Supply an absolute executable and directory. Select the environment
    /// explicitly with `env_clear` and `envs` on the command.
    ///
    /// # Errors
    /// Refuses relative paths and reports pipe and launch failures.
    pub fn spawn(mut command: Command) -> Result<Self> {
        if !Path::new(command.get_program()).is_absolute()
            || !command.get_current_dir().is_some_and(Path::is_absolute)
        {
            return Err(failure());
        }
        let (reader, writer) = io::pipe().map_err(|_| failure())?;
        fcntl(&reader, FcntlArg::F_SETFL(OFlag::O_NONBLOCK)).map_err(|_| failure())?;
        command
            .process_group(0)
            .stdin(Stdio::null())
            .stdout(writer.try_clone().map_err(|_| failure())?)
            .stderr(writer);
        let child = Owned::new(command.spawn().map_err(|_| failure())?);
        Ok(Self {
            reader,
            child,
            status: None,
        })
    }

    /// Read a bounded batch of private output, returning the final status
    /// only after EOF and leader exit. `None` does not imply an idle child.
    ///
    /// # Errors
    /// Drop the task on pipe or wait failure.
    pub fn poll(&mut self, mut emit: impl FnMut(&[u8])) -> Result<Option<ExitStatus>> {
        if self.status.is_none() {
            let mut bytes = [0; 8192];
            for _ in 0..16 {
                match self.reader.read(&mut bytes) {
                    Ok(0) => {
                        self.status = self.child.try_wait().map_err(|_| failure())?;
                        break;
                    }
                    Ok(n) => emit(&bytes[..n]),
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                    Err(_) => return Err(failure()),
                }
            }
        }
        Ok(self.status)
    }

    /// Request termination, preserving output for further reads.
    ///
    /// # Errors
    /// Reports failure to signal the owned process group.
    pub fn kill(&mut self) -> Result<()> {
        self.child.stop().map_err(|_| failure())
    }
}
