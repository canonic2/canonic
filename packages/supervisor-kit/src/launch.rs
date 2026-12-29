//! Detached re-execution and already-registered service activation.

use crate::{Error, Result};
use std::{
    ffi::OsString,
    fs::File,
    path::PathBuf,
    process::{Command, ExitStatus, Stdio},
};

#[cfg(all(windows, feature = "owned-command"))]
pub use crate::windows::{OwnedJob, spawn_owned_command};
#[cfg(windows)]
pub use crate::windows::{OwnedTree, spawn_owned_pipe_tree, spawn_owned_stdio_tree};

/// Redirect the Windows Rust/Win32 and CRT standard streams while retaining
/// non-inherited private copies for a protocol driver. Call before any I/O.
/// # Errors
/// Returns handle duplication or native/CRT redirection failures.
#[cfg(windows)]
pub fn protect_stdio() -> std::io::Result<(File, File)> {
    crate::windows::protect_stdio()
}

/// A worker's kill-on-close Job Object. Explicit detached launches must use the
/// native breakaway path; ordinary children remain in the worker's job.
#[cfg(windows)]
pub struct WorkerContainment {
    _job: std::os::windows::io::OwnedHandle,
}

/// Contain the current inert worker before it receives effect authority.
/// Keep the guard for its entire lifetime. Unsupported nesting refuses.
/// # Errors
/// Returns native Job Object creation, configuration or assignment failures.
#[cfg(windows)]
pub fn contain_worker() -> Result<WorkerContainment> {
    Ok(WorkerContainment {
        _job: crate::windows::contain_worker()?,
    })
}

/// The client can start through either detached spawn or an OS registration.
pub trait Launcher {
    /// Request startup; readiness is observed separately over the private endpoint.
    ///
    /// # Errors
    /// Returns activation or process-start errors, never an application result.
    fn start(&self) -> Result<()>;

    /// Request startup and return the started process when this launcher
    /// can observe it, so a readiness wait can report its failure at once.
    /// The default starts through [`Launcher::start`] and observes nothing.
    ///
    /// # Errors
    /// As [`Launcher::start`].
    fn launch(&self) -> Result<Launched> {
        self.start().map(|()| Launched::default())
    }
}

/// The process a launcher started, when it can be observed.
#[derive(Default)]
pub struct Launched(Option<std::thread::JoinHandle<std::io::Result<ExitStatus>>>);

impl Launched {
    /// A child whose reaper thread returns its exit status, as from
    /// [`Spawn::start_reaped`].
    #[must_use]
    pub fn reaped(reaper: std::thread::JoinHandle<std::io::Result<ExitStatus>>) -> Self {
        Self(Some(reaper))
    }

    /// Whether the observed child has exited; never true for an unobserved one.
    pub(crate) fn exited(&self) -> bool {
        self.0
            .as_ref()
            .is_some_and(std::thread::JoinHandle::is_finished)
    }

    /// The child's status once it has exited unsuccessfully. A successful
    /// exit, an unobserved child and a failed reaper return `None`.
    pub(crate) fn failure(&mut self) -> Option<ExitStatus> {
        if !self.exited() {
            return None;
        }
        match self.0.take()?.join() {
            Ok(Ok(status)) if !status.success() => Some(status),
            _ => None,
        }
    }
}

/// Re-execute the current binary with a hidden product subcommand.
pub struct Spawn {
    /// Hidden subcommand and arguments, including the explicit root when selected.
    pub args: Vec<OsString>,
    /// Complete environment; all inherited variables are cleared first. On
    /// Windows the client's `SystemRoot` is added unless this list sets it,
    /// because sockets cannot start without it.
    pub environment: Vec<(OsString, OsString)>,
    /// Product-owned log already opened with its chosen privacy policy.
    pub log: File,
    /// Explicit working directory, independent of the client's working directory.
    pub directory: PathBuf,
}

impl Spawn {
    /// Spawn and arrange kernel-wait reaping in a client thread.
    ///
    /// # Errors
    /// Returns unsupported, executable lookup, descriptor duplication or spawn errors.
    pub fn start_reaped(&self) -> Result<std::thread::JoinHandle<std::io::Result<ExitStatus>>> {
        self.start_reaped_from(&std::env::current_exe()?)
    }

    /// Launch a product-authorized immutable executable instead of this process's
    /// image. The product validates and retains that image for re-execution.
    /// This preserves the detached environment, streams and native reaper.
    /// # Errors
    /// Returns invalid relative paths, unsupported hosts or spawn errors.
    pub fn start_reaped_from(
        &self,
        executable: &std::path::Path,
    ) -> Result<std::thread::JoinHandle<std::io::Result<ExitStatus>>> {
        #[cfg(unix)]
        let mut child = self.start_detached_from(executable)?;
        #[cfg(not(any(unix, windows)))]
        let mut child = spawn_detached(&mut self.command_for(executable)?)?;
        #[cfg(windows)]
        let mut child = crate::windows::spawn_detached(&self.command_for(executable)?, &self.log)?;
        Ok(std::thread::spawn(move || child.wait()))
    }

    /// Launch a detached Unix child from a product-authorized image. The
    /// caller retains the native child handle for peer proof and must reap it.
    /// # Errors
    /// Returns invalid relative paths, unsupported hosts or spawn errors.
    #[cfg(unix)]
    pub fn start_detached_from(&self, executable: &std::path::Path) -> Result<std::process::Child> {
        Ok(spawn_detached(&mut self.command_for(executable)?)?)
    }

    fn command_for(&self, executable: &std::path::Path) -> Result<Command> {
        crate::supported()?;
        if !executable.is_absolute() {
            return Err(Error::Options);
        }
        let mut command = Command::new(executable);
        command
            .args(&self.args)
            .env_clear()
            .envs(self.environment.iter().cloned())
            .current_dir(&self.directory);
        #[cfg(not(windows))]
        command
            .stdin(Stdio::null())
            .stdout(self.log.try_clone()?)
            .stderr(self.log.try_clone()?);
        #[cfg(windows)]
        supply_system_root(&mut command);
        Ok(command)
    }
}

// Winsock needs SystemRoot to load its providers after env_clear.
#[cfg(windows)]
pub(crate) fn supply_system_root(command: &mut Command) {
    let provided = command
        .get_envs()
        .any(|(name, _)| name.eq_ignore_ascii_case("SystemRoot"));
    if !provided && let Some(root) = std::env::var_os("SystemRoot") {
        command.env("SystemRoot", root);
    }
}

#[cfg(not(windows))]
fn spawn_detached(command: &mut Command) -> std::io::Result<std::process::Child> {
    detach(command);
    command.spawn()
}

impl Launcher for Spawn {
    fn start(&self) -> Result<()> {
        self.start_reaped()?;
        Ok(())
    }

    fn launch(&self) -> Result<Launched> {
        self.start_reaped().map(Launched::reaped)
    }
}

#[cfg(unix)]
#[allow(
    unsafe_code,
    reason = "std exposes no safe pre-exec hook; the child makes only direct system calls"
)]
fn detach(command: &mut Command) {
    use std::os::unix::process::CommandExt;
    // SAFETY: the callback captures no state, allocates nothing and takes no locks.
    // setsid creates both a new session and a new process group before exec.
    unsafe {
        command.pre_exec(|| {
            close_inherited_on_exec();
            nix::unistd::setsid()
                .map(|_| ())
                .map_err(std::io::Error::from)
        });
    }
}

/// Keep only the standard streams across exec. A client can itself inherit a
/// caller's pipe; a manager holding it would delay the caller's EOF until the
/// manager exits. Descriptors are marked rather than closed because std
/// reports a failed exec over one of them.
#[cfg(unix)]
#[allow(
    unsafe_code,
    reason = "std and nix expose no descriptor-range call; each block states its invariants"
)]
fn close_inherited_on_exec() {
    use nix::libc;
    /// Bounds the scan where the descriptor limit is effectively unlimited.
    const SCAN_LIMIT: libc::c_int = 1 << 16;
    let mark = |descriptor: libc::c_int| {
        // SAFETY: the call takes only integers. An unused number fails with
        // EBADF and changes nothing.
        unsafe { libc::fcntl(descriptor, libc::F_SETFD, libc::FD_CLOEXEC) };
    };
    // SAFETY: the call takes only integers and changes only descriptor flags.
    // Linux before 5.11 refuses it, leaving the scan below.
    #[cfg(target_os = "linux")]
    if unsafe {
        libc::syscall(
            libc::SYS_close_range,
            3,
            libc::c_uint::MAX,
            libc::CLOSE_RANGE_CLOEXEC,
        )
    } == 0
    {
        return;
    }
    #[cfg(target_os = "macos")]
    {
        let mut open = [libc::proc_fdinfo {
            proc_fd: 0,
            proc_fdtype: 0,
        }; 1024];
        let capacity = size_of_val(&open);
        // SAFETY: the pointer and size describe `open`, which outlives the
        // call; the kernel writes whole entries and returns their byte count.
        let written = unsafe {
            libc::proc_pidinfo(
                libc::getpid(),
                libc::PROC_PIDLISTFDS,
                0,
                open.as_mut_ptr().cast(),
                libc::c_int::try_from(capacity).unwrap_or(0),
            )
        };
        // A failed call returns nothing, and a full list may be incomplete.
        let written = usize::try_from(written).unwrap_or(0);
        if (1..capacity).contains(&written) {
            for entry in &open[..written / size_of::<libc::proc_fdinfo>()] {
                if entry.proc_fd > 2 {
                    mark(entry.proc_fd);
                }
            }
            return;
        }
    }
    // SAFETY: the call takes no arguments and reads the process's own limit.
    let limit = unsafe { libc::getdtablesize() }.min(SCAN_LIMIT);
    (3..limit).for_each(mark);
}
#[cfg(not(any(unix, windows)))]
fn detach(_: &mut Command) {}

/// Activate an existing service registration. Registration and removal are product work.
pub enum Service {
    /// Full launchd service target, e.g. `gui/501/com.example.acme`.
    Launchd(String),
    /// A systemd user unit name, e.g. `acme-manager.service`.
    Systemd(String),
    /// A Windows Task Scheduler task name, e.g. `Acme\Manager`.
    ScheduledTask(String),
}
impl Launcher for Service {
    fn start(&self) -> Result<()> {
        let mut command = match self {
            Self::Launchd(target) if cfg!(target_os = "macos") => {
                let mut c = Command::new("/bin/launchctl");
                c.args(["kickstart", target]);
                c
            }
            Self::Systemd(unit) if cfg!(target_os = "linux") => {
                if unit.starts_with('-') {
                    return Err(Error::Options);
                }
                let mut c = Command::new("/usr/bin/systemctl");
                c.args(["--user", "start", "--", unit]);
                c
            }
            Self::ScheduledTask(task) if cfg!(windows) => {
                scheduled_task_command(task, std::env::var_os("SystemRoot"))?
            }
            _ => return Err(Error::Unsupported),
        };
        // Activation doesn't execute the manager as a client child. The registration
        // supplies its environment; no caller variables are forwarded to the service.
        command.env_clear();
        // systemctl finds the user manager through its runtime directory, which
        // logind always creates at this path.
        #[cfg(target_os = "linux")]
        command.env(
            "XDG_RUNTIME_DIR",
            format!("/run/user/{}", nix::unistd::geteuid()),
        );
        if cfg!(windows) {
            // schtasks itself needs the system directories.
            for name in ["SystemRoot", "windir"] {
                if let Some(value) = std::env::var_os(name) {
                    command.env(name, value);
                }
            }
        }
        let status = command
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()?;
        if status.success() {
            Ok(())
        } else {
            Err(Error::Io(std::io::Error::other(
                "service activation failed",
            )))
        }
    }
}

/// Build without launching so validation never activates a real registration.
fn scheduled_task_command(task: &str, system_root: Option<OsString>) -> Result<Command> {
    if task.starts_with(['-', '/']) {
        return Err(Error::Options);
    }
    let root = PathBuf::from(system_root.ok_or(Error::Options)?);
    if !root.is_absolute() {
        return Err(Error::Options);
    }
    let mut command = Command::new(root.join("System32").join("schtasks.exe"));
    command.args(["/Run", "/TN", task]);
    Ok(command)
}

#[cfg(test)]
mod tests {
    //! Validate scheduler executable selection and arguments without activating tasks.

    use super::*;

    #[test]
    fn scheduled_task_uses_an_absolute_system_executable_and_one_task_argument() {
        let root = std::env::current_dir().unwrap();
        let task = r"\Acme\Manager with spaces";
        let command = scheduled_task_command(task, Some(root.clone().into_os_string())).unwrap();
        assert_eq!(
            command.get_program(),
            root.join("System32").join("schtasks.exe")
        );
        assert_eq!(
            command.get_args().map(OsString::from).collect::<Vec<_>>(),
            ["/Run", "/TN", task].map(OsString::from)
        );
    }

    #[test]
    fn scheduled_task_refuses_missing_empty_or_relative_system_root() {
        for root in [None, Some(OsString::new()), Some("Windows".into())] {
            assert!(matches!(
                scheduled_task_command(r"Acme\Manager", root),
                Err(Error::Options)
            ));
        }
    }

    #[test]
    fn scheduled_task_refuses_option_like_task_names() {
        let root = std::env::current_dir().unwrap().into_os_string();
        for task in ["-Run", "/Run"] {
            assert!(matches!(
                scheduled_task_command(task, Some(root.clone())),
                Err(Error::Options)
            ));
        }
    }
}
