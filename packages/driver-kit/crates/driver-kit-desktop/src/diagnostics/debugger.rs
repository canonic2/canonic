//! Debugger commands, through the `lldb` in Xcode or its Command Line Tools.
use super::{absolute, run};
use canonic_driver_kit_core::error::Result;
use std::{num::NonZeroU32, path::PathBuf, time::Duration};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Debuggee {
    /// Attach to a running process. It stays paused while the commands run and
    /// continues when they end. macOS asks for a password unless Developer Mode
    /// is enabled, and refuses the processes [`super::memory`] describes.
    Process(NonZeroU32),
    /// Open a program's file. It runs only if a command starts it.
    Program(PathBuf),
    /// Open a core dump, with the program that wrote it when it is known.
    Core {
        file: PathBuf,
        program: Option<PathBuf>,
    },
}

/// Run `lldb` commands in order and return everything it printed. `options` are
/// extra arguments for `lldb`, such as `--arch`. It doesn't read `.lldbinit`.
/// Commands can change the process, and can run programs and
/// Python code with the host's own rights.
///
/// # Errors
/// `PLATFORM_FAILED` carries the `diagnostic` of a command that failed.
/// `TIMEOUT` stops `lldb`, which can also end the process it was attached to.
pub async fn debug(
    debuggee: &Debuggee,
    commands: &[&str],
    options: &[&str],
    timeout: Duration,
) -> Result<String> {
    let pid;
    let mut args = vec!["lldb", "--batch", "--no-lldbinit", "--no-use-colors"];
    match debuggee {
        Debuggee::Process(process) => {
            pid = process.to_string();
            args.extend(["--attach-pid", &pid]);
        }
        Debuggee::Program(path) => args.extend(["--file", absolute(path)?]),
        Debuggee::Core { file, program } => {
            args.extend(["--core", absolute(file)?]);
            if let Some(program) = program {
                args.extend(["--file", absolute(program)?]);
            }
        }
    }
    args.extend(options);
    for command in commands {
        args.extend(["--one-line", command]);
    }
    run("/usr/bin/xcrun", &args, timeout).await
}
