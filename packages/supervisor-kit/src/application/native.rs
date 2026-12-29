//! Own the original native process until every signal has been delivered.
use super::{Failure, Result};
use std::{
    io::{self, Read},
    process::Command,
    sync::{Arc, Mutex},
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

#[cfg(unix)]
type Child = std::process::Child;
#[cfg(windows)]
type Child = crate::launch::OwnedTree;

#[derive(Default)]
pub(super) struct Capture {
    tail: std::collections::VecDeque<u8>,
    matched: bool,
}

impl Capture {
    pub(super) fn snapshot(&self) -> (Vec<u8>, bool) {
        (self.tail.iter().copied().collect(), self.matched)
    }
}

pub(super) struct Tree {
    child: Child,
    capture: Arc<Mutex<Capture>>,
    reader: Option<JoinHandle<()>>,
    #[cfg(unix)]
    wake: Option<io::PipeWriter>,
}

impl Tree {
    pub(super) fn spawn(
        capture: Arc<Mutex<Capture>>,
        command: Command,
        limit: usize,
        marker: Option<&[u8]>,
    ) -> Result<Self> {
        if marker.is_some_and(|m| m.is_empty() || m.len() > 65536) {
            return Err(Failure::Invalid);
        }
        let (mut input, writer) = io::pipe()?;
        #[cfg(unix)]
        let (stop, wake) = io::pipe()?;
        let output = capture.clone();
        let pattern = marker.map(<[u8]>::to_vec);
        let reader = thread::Builder::new()
            .name("application-output".into())
            .spawn(move || {
                let mut buffer = [0; 8192];
                let mut pending = Vec::new();
                #[cfg(unix)]
                let mut drain = None;
                loop {
                    #[cfg(unix)]
                    if !readable(&input, &stop, &mut drain) {
                        return;
                    }
                    let count = match input.read(&mut buffer) {
                        Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                        Err(_) | Ok(0) => return,
                        Ok(count) => count,
                    };
                    let bytes = &buffer[..count];
                    let mut state = output.lock().expect("output");
                    if let Some(needle) = &pattern
                        && !state.matched
                    {
                        pending.extend_from_slice(bytes);
                        state.matched = pending.windows(needle.len()).any(|s| s == needle);
                        let remove = pending.len().saturating_sub(needle.len() - 1);
                        pending.drain(..remove);
                    }
                    if limit > 0 {
                        let excess = (state.tail.len() + count).saturating_sub(limit);
                        let discard = excess.min(state.tail.len());
                        state.tail.drain(..discard);
                        state.tail.extend(&bytes[excess - discard..]);
                    }
                }
            })?;
        #[cfg(unix)]
        let child = spawn(command, writer)?;
        #[cfg(windows)]
        let child = spawn(command, &writer)?;
        Ok(Self {
            child,
            capture,
            reader: Some(reader),
            #[cfg(unix)]
            wake: Some(wake),
        })
    }

    pub(super) fn id(&self) -> u32 {
        self.child.id()
    }

    pub(super) fn snapshot(&self) -> (Vec<u8>, bool) {
        let capture = self.capture.lock().expect("output");
        capture.snapshot()
    }

    #[cfg(unix)]
    pub(super) fn exited(&self) -> Result<bool> {
        use rustix::process::{Pid, WaitId, WaitIdOptions, waitid};
        let pid = Pid::from_raw(self.id().cast_signed()).expect("positive child PID");
        match waitid(
            WaitId::Pid(pid),
            WaitIdOptions::EXITED | WaitIdOptions::NOHANG | WaitIdOptions::NOWAIT,
        ) {
            Ok(status) => Ok(status.is_some()),
            Err(rustix::io::Errno::INTR) => Ok(false),
            Err(error) => Err(io::Error::from(error).into()),
        }
    }

    #[cfg(windows)]
    pub(super) fn exited(&self) -> Result<bool> {
        Ok(self.child.exited()?)
    }

    /// Keep an unreaped Unix leader through the last group signal. A reused
    /// numeric PID can never authorize signalling another process group.
    #[cfg(unix)]
    fn signal(&self, signal: nix::sys::signal::Signal) -> Result<()> {
        use nix::{errno::Errno, sys::signal::killpg, unistd::Pid};
        // Refuse the signal if an external reaper has already consumed the leader.
        self.exited()?;
        match killpg(Pid::from_raw(self.id().cast_signed()), signal) {
            Ok(()) | Err(Errno::ESRCH) => Ok(()),
            // Darwin denies signals to a group consisting entirely of zombies.
            #[cfg(target_os = "macos")]
            Err(Errno::EPERM) if self.exited()? && no_live_members(self.id())? => Ok(()),
            Err(error) => Err(io::Error::from(error).into()),
        }
    }

    pub(super) fn finish(&mut self, requested: bool, deadline: Instant) -> Result<()> {
        #[cfg(unix)]
        if !requested && !self.exited()? {
            self.signal(nix::sys::signal::Signal::SIGTERM)?;
        }
        if requested || cfg!(unix) {
            while Instant::now() < deadline && !self.exited()? {
                thread::sleep(Duration::from_millis(10));
            }
        }
        #[cfg(unix)]
        {
            self.signal(nix::sys::signal::Signal::SIGKILL)?;
            self.child.wait()?;
            drop(self.wake.take());
        }
        #[cfg(windows)]
        {
            if !self.child.empty()? {
                self.child.terminate()?;
            }
            while !self.child.empty()? {
                thread::sleep(Duration::from_millis(10));
            }
        }
        if let Some(reader) = self.reader.take() {
            let _ = reader.join();
        }
        Ok(())
    }
}

// An escaped descendant may hold the pipe open. Closing the separate wake
// pipe interrupts poll even when that descendant writes nothing. Finish
// draining buffered diagnostics, with a bound for a continuously busy writer.
#[cfg(unix)]
fn readable(input: &io::PipeReader, stop: &io::PipeReader, drain: &mut Option<Instant>) -> bool {
    use nix::poll::{PollFd, PollFlags, PollTimeout, poll};
    use std::os::fd::AsFd;
    let mut fds = [
        PollFd::new(input.as_fd(), PollFlags::POLLIN),
        PollFd::new(stop.as_fd(), PollFlags::POLLIN),
    ];
    loop {
        if drain.is_some_and(|until| Instant::now() >= until) {
            return false;
        }
        match poll(&mut fds, PollTimeout::NONE) {
            Err(nix::errno::Errno::EINTR) => {}
            Err(_) => return false,
            Ok(_) => {
                if !fds[1].revents().unwrap_or_else(PollFlags::empty).is_empty() && drain.is_none()
                {
                    *drain = Some(Instant::now() + Duration::from_millis(100));
                }
                return !fds[0].revents().unwrap_or_else(PollFlags::empty).is_empty();
            }
        }
    }
}

#[cfg(target_os = "macos")]
fn no_live_members(group: u32) -> Result<bool> {
    use libproc::processes::{ProcFilter, pids_by_type};
    use nix::unistd::{Pid, getpgid};
    // libproc consults errno for an empty list. Clear the prior EPERM.
    nix::errno::Errno::clear();
    for member in pids_by_type(ProcFilter::ByProgramGroup { pgrpid: group })? {
        // getpgid excludes zombies and rechecks current membership.
        match getpgid(Some(Pid::from_raw(member.cast_signed()))) {
            Ok(id) if id.as_raw() == group.cast_signed() => return Ok(false),
            Ok(_) | Err(nix::errno::Errno::ESRCH) => {}
            Err(error) => return Err(io::Error::from(error).into()),
        }
    }
    Ok(true)
}

impl Drop for Tree {
    fn drop(&mut self) {
        if self.reader.is_some() {
            let _ = self.finish(false, Instant::now());
        }
    }
}

#[cfg(unix)]
fn spawn(mut command: Command, writer: io::PipeWriter) -> io::Result<Child> {
    use std::{os::unix::process::CommandExt, process::Stdio};
    command
        .process_group(0)
        .stdin(Stdio::null())
        .stdout(writer.try_clone()?)
        .stderr(writer)
        .spawn()
}

#[cfg(windows)]
fn spawn(command: Command, writer: &io::PipeWriter) -> io::Result<Child> {
    use std::os::windows::io::AsHandle;
    let null = std::fs::File::open(r"\\.\NUL")?;
    crate::launch::spawn_owned_stdio_tree(
        command,
        [null.as_handle(), writer.as_handle(), writer.as_handle()],
    )
}
