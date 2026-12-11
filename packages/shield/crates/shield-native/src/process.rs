//! Owns the direct child and original group, signals, escalation and reaping.
use super::Error;
#[cfg(test)]
use crate::policy;
use nix::{
    sys::signal::{Signal, kill, killpg},
    unistd::Pid,
};
use rustix::process::{WaitId, WaitIdOptions, waitid};
use std::{
    os::unix::process::{CommandExt, ExitStatusExt},
    process::{Child, Command, Stdio},
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

pub struct Signals {
    flag: Arc<AtomicUsize>,
    ids: Vec<signal_hook::SigId>,
}
impl Signals {
    /// Install the process's scoped interrupt observer.
    ///
    /// # Errors
    /// Returns an error if the observer cannot be installed.
    pub fn new() -> Result<Self, Error> {
        let mut value = Self {
            flag: Arc::new(AtomicUsize::new(0)),
            ids: vec![],
        };
        for signal in [
            signal_hook::consts::SIGINT,
            signal_hook::consts::SIGTERM,
            signal_hook::consts::SIGHUP,
        ] {
            value.ids.push(signal_hook::flag::register_usize(
                signal,
                Arc::clone(&value.flag),
                usize::try_from(signal).map_err(|_| Error::Unsupported)?,
            )?);
        }
        Ok(value)
    }
    #[must_use]
    pub fn interrupted(&self) -> bool {
        self.flag.load(Ordering::SeqCst) != 0
    }
    #[must_use]
    pub fn exit_code(&self) -> Option<u8> {
        self.signal()
            .and_then(|signal| u8::try_from(128 + signal as i32).ok())
    }
    fn signal(&self) -> Option<Signal> {
        i32::try_from(self.flag.load(Ordering::SeqCst))
            .ok()
            .and_then(|n| Signal::try_from(n).ok())
    }
}
impl Drop for Signals {
    fn drop(&mut self) {
        for id in self.ids.drain(..) {
            signal_hook::low_level::unregister(id);
        }
    }
}

pub struct Outcome {
    pub code: u8,
    pub status: &'static str,
    pub exit_code: Option<i32>,
    pub signal: Option<i32>,
}
pub struct OwnedChild {
    child: Child,
    finished: bool,
}
impl OwnedChild {
    #[must_use]
    pub fn id(&self) -> u32 {
        self.child.id()
    }
    /// Stop and reap this owned process and its descendants.
    ///
    /// # Errors
    /// Returns an error when cleanup fails or cannot be observed.
    pub fn abort(&mut self) -> Result<Outcome, Error> {
        self.finish_owned()?;
        let status = self.child.wait()?;
        self.finished = true;
        Ok(Outcome {
            code: 2,
            status: "aborted-after-launch",
            exit_code: status.code(),
            signal: status.signal(),
        })
    }
    #[cfg(test)]
    fn spawn_fixture(request: &policy::Request) -> Result<Self, Error> {
        Self::spawn(&super::launch::EffectiveLaunch::process_fixture(request)?)
    }
    /// Start the exact prepared launch after the caller has authorized it.
    ///
    /// # Errors
    /// Returns an error if the native child cannot be started under ownership.
    pub fn spawn(launch: &super::launch::EffectiveLaunch) -> Result<Self, Error> {
        let _trace = shield_trace::span("child.spawn");
        let child = command(launch).spawn()?;
        Ok(Self {
            child,
            finished: false,
        })
    }
    fn send(&self, signal: Signal) -> Result<(), Error> {
        // Never signal a numeric group after reaping its leader: the PID/PGID
        // may have been reused. This guard is the sole waiter for that child.
        if self.finished {
            return Err(Error::Changed);
        }
        // Attempt both destinations even if one fails. The direct child can
        // leave its original group; never signal the group it subsequently joins.
        // A child still in the original group may receive the signal twice.
        let child = self.send_child(signal);
        let group = self.send_group(signal);
        child.and(group)
    }
    fn send_child(&self, signal: Signal) -> Result<(), Error> {
        let pid = Pid::from_raw(i32::try_from(self.child.id()).map_err(|_| Error::Changed)?);
        match kill(pid, signal) {
            Ok(()) | Err(nix::errno::Errno::ESRCH) => Ok(()),
            // Like group signalling, Darwin can reject a zombie. Only a
            // non-reaping wait on this exact child establishes its exit.
            Err(nix::errno::Errno::EPERM) if self.exited()? => Ok(()),
            Err(error) => Err(std::io::Error::from(error).into()),
        }
    }
    fn send_group(&self, signal: Signal) -> Result<(), Error> {
        let pid = Pid::from_raw(i32::try_from(self.child.id()).map_err(|_| Error::Changed)?);
        match killpg(pid, signal) {
            Ok(()) | Err(nix::errno::Errno::ESRCH) => Ok(()),
            // Darwin returns EPERM for an existing group containing only
            // zombies. Do not confuse that with permission to ignore a real
            // signal failure: require an empty live-group observation.
            Err(nix::errno::Errno::EPERM) if self.group_quiescent()? => Ok(()),
            Err(e) => Err(std::io::Error::from(e).into()),
        }
    }
    #[cfg(target_os = "macos")]
    fn group_quiescent(&self) -> Result<bool, Error> {
        use libproc::processes::{ProcFilter, pids_by_type};
        // libproc's safe wrapper distinguishes an empty list from failure via
        // errno, but does not clear a prior syscall's errno itself. A missing
        // original group after leader movement is a valid empty observation.
        nix::errno::Errno::clear();
        let members = pids_by_type(ProcFilter::ByProgramGroup {
            pgrpid: self.child.id(),
        })?;
        for pid in members {
            let pid = Pid::from_raw(i32::try_from(pid).map_err(|_| Error::Changed)?);
            // Darwin getpgid excludes zombies. Recheck membership because a
            // listed PID may exit or move to another group before inspection.
            match nix::unistd::getpgid(Some(pid)) {
                Ok(group) if u32::try_from(group.as_raw()).ok() == Some(self.child.id()) => {
                    return Ok(false);
                }
                Ok(_) | Err(nix::errno::Errno::ESRCH) => {}
                Err(error) => return Err(std::io::Error::from(error).into()),
            }
        }
        Ok(true)
    }
    #[cfg(target_os = "linux")]
    fn group_quiescent(&self) -> Result<bool, Error> {
        let proc = std::fs::File::open("/proc")?;
        if rustix::fs::fstatfs(&proc)
            .map_err(std::io::Error::from)?
            .f_type
            != rustix::fs::PROC_SUPER_MAGIC
        {
            return Err(Error::Unsupported);
        }
        let own = std::fs::read("/proc/self/stat")?;
        let own_pid = own
            .split(|byte| *byte == b' ')
            .next()
            .and_then(|bytes| std::str::from_utf8(bytes).ok())
            .and_then(|pid| pid.parse::<u32>().ok());
        let own_group =
            u32::try_from(nix::unistd::getpgrp().as_raw()).map_err(|_| Error::Unsupported)?;
        if own.len() > 8192
            || own_pid != Some(std::process::id())
            || linux_live_group(&own)? != Some(own_group)
        {
            return Err(Error::Unsupported);
        }
        for (count, entry) in std::fs::read_dir("/proc")?.enumerate() {
            if count >= 65_536 {
                return Err(Error::CleanupIncomplete);
            }
            let entry = entry?;
            if !entry
                .file_name()
                .as_encoded_bytes()
                .iter()
                .all(u8::is_ascii_digit)
            {
                continue;
            }
            let Some(text) = read_proc_stat(&entry.path().join("stat"))? else {
                continue;
            };
            if linux_live_group(&text)? == Some(self.child.id()) {
                return Ok(false);
            }
        }
        Ok(true)
    }
    fn exited(&self) -> Result<bool, Error> {
        let pid = rustix::process::Pid::from_raw(
            i32::try_from(self.child.id()).map_err(|_| Error::Changed)?,
        )
        .ok_or(Error::Changed)?;
        match waitid(
            WaitId::Pid(pid),
            WaitIdOptions::EXITED | WaitIdOptions::NOHANG | WaitIdOptions::NOWAIT,
        ) {
            Ok(status) => Ok(status.is_some()),
            Err(rustix::io::Errno::INTR) => Ok(false),
            Err(error) => Err(std::io::Error::from(error).into()),
        }
    }
    fn finish_owned(&self) -> Result<(), Error> {
        let started = Instant::now();
        loop {
            self.send(Signal::SIGKILL)?;
            if self.group_quiescent()? && self.exited()? {
                return Ok(());
            }
            if started.elapsed() >= Duration::from_millis(500) {
                return Err(Error::CleanupIncomplete);
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }
    /// Wait for the owned child until completion, interruption or deadline.
    ///
    /// # Errors
    /// Returns an error if waiting or process cleanup fails.
    pub fn wait(
        &mut self,
        signals: &Signals,
        started: Instant,
        timeout: u64,
    ) -> Result<Outcome, Error> {
        let _trace = shield_trace::span("child.wait");
        let mut stopping = None;
        loop {
            // Observe exit without reaping so the original leader still reserves
            // its PID while final group cleanup runs. Leader exit during a grace
            // period must not skip KILL for descendants that ignored the signal.
            if self.exited()?
                && stopping.is_none_or(|(time, _, _): (Instant, &str, u8)| {
                    time.elapsed() >= Duration::from_millis(500)
                })
            {
                self.finish_owned()?;
                let status = self.child.wait()?;
                self.finished = true;
                let (kind, code) = stopping.map_or_else(
                    || {
                        (
                            if status.success() {
                                "completed"
                            } else {
                                "failed"
                            },
                            status
                                .code()
                                .and_then(|n| u8::try_from(n).ok())
                                .unwrap_or_else(|| {
                                    u8::try_from(128 + status.signal().unwrap_or(0)).unwrap_or(2)
                                }),
                        )
                    },
                    |(_, kind, code)| (kind, code),
                );
                return Ok(Outcome {
                    code,
                    status: kind,
                    exit_code: status.code(),
                    signal: status.signal(),
                });
            }
            if let Some((time, _, _)) = stopping {
                if Instant::now().duration_since(time) >= Duration::from_millis(500) {
                    self.send(Signal::SIGKILL)?;
                }
            } else if let Some(signal) = signals.signal() {
                self.send(signal)?;
                stopping = Some((
                    Instant::now(),
                    "cancelled",
                    u8::try_from(128 + signal as i32).unwrap_or(2),
                ));
            } else if started.elapsed().as_millis() >= u128::from(timeout) {
                self.send(Signal::SIGTERM)?;
                stopping = Some((Instant::now(), "timed-out", 124));
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

fn command(launch: &super::launch::EffectiveLaunch) -> Command {
    let request = launch.request();
    let mut command = Command::new(&request.executable);
    command
        .env_clear()
        .envs(launch.environment())
        .args(&request.arguments)
        .current_dir(&request.cwd)
        .stdin(Stdio::inherit())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit())
        .process_group(0);
    command
}
impl Drop for OwnedChild {
    fn drop(&mut self) {
        if !self.finished {
            if let Err(error) = self.finish_owned() {
                eprintln!("Shield child/group cleanup failed: {error}");
            }
            if let Err(error) = self.child.wait() {
                eprintln!("Shield child reap failed: {error}");
            }
        }
    }
}

#[cfg(any(target_os = "linux", test))]
fn proc_entry_gone(error: &std::io::Error) -> bool {
    error.kind() == std::io::ErrorKind::NotFound
        || error
            .raw_os_error()
            .is_some_and(|value| nix::errno::Errno::from_raw(value) == nix::errno::Errno::ESRCH)
}

#[cfg(any(target_os = "linux", test))]
fn read_proc_stat(path: &std::path::Path) -> Result<Option<Vec<u8>>, Error> {
    use std::io::Read as _;
    let file = match std::fs::File::open(path) {
        Ok(file) => file,
        Err(error) if proc_entry_gone(&error) => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    let mut text = Vec::new();
    match file.take(8193).read_to_end(&mut text) {
        Ok(_) => {}
        Err(error) if proc_entry_gone(&error) => return Ok(None),
        Err(error) => return Err(error.into()),
    }
    if text.len() > 8192 {
        return Err(Error::Unsupported);
    }
    Ok(Some(text))
}

#[cfg(target_os = "linux")]
fn linux_live_group(stat: &[u8]) -> Result<Option<u32>, Error> {
    // comm may contain spaces and parentheses; fields follow its final closing delimiter.
    let end = stat
        .windows(2)
        .rposition(|part| part == b") ")
        .ok_or(Error::Unsupported)?;
    let fields = std::str::from_utf8(&stat[end + 2..]).map_err(|_| Error::Unsupported)?;
    let mut fields = fields.split_ascii_whitespace();
    let state = fields.next().ok_or(Error::Unsupported)?;
    let _parent = fields.next().ok_or(Error::Unsupported)?;
    let group = fields
        .next()
        .and_then(|group| group.parse().ok())
        .ok_or(Error::Unsupported)?;
    Ok((!matches!(state, "Z" | "X" | "x")).then_some(group))
}

#[cfg(test)]
mod tests;
