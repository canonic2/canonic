//! Kernel facts the protocol relies on: process start times, readiness, a
//! flush and a rename that never replaces. Other platforms refuse them all.

#[cfg(any(target_os = "macos", target_os = "linux"))]
pub(super) use native::{publish, readable, started, sync, wait};
#[cfg(not(any(target_os = "macos", target_os = "linux")))]
pub(super) use refused::{publish, readable, started, sync, wait};

#[cfg(any(target_os = "macos", target_os = "linux"))]
mod native {
    use super::super::Result;
    use crate::net::{Listener, Stream};
    use nix::{
        errno::Errno,
        poll::{PollFd, PollFlags, PollTimeout, poll},
    };
    use std::{fs::File, io, os::fd::AsFd, path::Path, time::Duration};

    /// When a live process of this user started, in this platform's own form,
    /// or `None` once it has exited. A zombie has exited.
    #[cfg(target_os = "macos")]
    pub(in super::super) fn started(pid: u32) -> Result<Option<String>> {
        use libproc::{bsd_info::BSDInfo, proc_pid::pidinfo};
        use nix::{sys::signal::kill, unistd::Pid};
        const ZOMBIE: u32 = 5;
        let Some(id) = i32::try_from(pid).ok().filter(|id| *id > 0) else {
            return Ok(None);
        };
        // A process that is just exiting can fail the query before it becomes a
        // zombie, so ask again before giving up.
        for _ in 0..20 {
            // A nonzero argument also reports zombies instead of hiding them.
            if let Ok(info) = pidinfo::<BSDInfo>(id, 1) {
                if info.pbi_status == ZOMBIE {
                    return Ok(None);
                }
                crate::endpoint::check_uid(info.pbi_uid, nix::unistd::geteuid().as_raw())?;
                return Ok(Some(format!(
                    "{}.{:06}",
                    info.pbi_start_tvsec, info.pbi_start_tvusec
                )));
            }
            // The query reports no usable cause. Only a missing process is an exit.
            match kill(Pid::from_raw(id), None) {
                Err(Errno::ESRCH) => return Ok(None),
                Err(Errno::EPERM) => return Err(crate::Error::Peer.into()),
                _ => std::thread::sleep(Duration::from_millis(5)),
            }
        }
        Err(io::Error::other("process identity unavailable").into())
    }

    /// When a live process of this user started, in this platform's own form,
    /// or `None` once it has exited. A zombie has exited.
    #[cfg(target_os = "linux")]
    pub(in super::super) fn started(pid: u32) -> Result<Option<String>> {
        let malformed = || io::Error::from(io::ErrorKind::InvalidData);
        let read = |name: &str| match std::fs::read_to_string(format!("/proc/{pid}/{name}")) {
            Ok(text) => Ok(Some(text)),
            Err(error)
                if error.kind() == io::ErrorKind::NotFound
                    || error.raw_os_error() == Some(Errno::ESRCH as i32) =>
            {
                Ok(None)
            }
            Err(error) => Err(error),
        };
        let (Some(status), Some(stat)) = (read("status")?, read("stat")?) else {
            return Ok(None);
        };
        // The command name can contain spaces and parentheses; fields follow
        // its last one. State is field 3 of proc(5) and the start is field 22.
        let (_, fields) = stat.rsplit_once(')').ok_or_else(malformed)?;
        let mut fields = fields.split_ascii_whitespace();
        if matches!(fields.next(), Some("Z" | "X" | "x")) {
            return Ok(None);
        }
        let ticks = fields.nth(18).ok_or_else(malformed)?;
        let user = status
            .lines()
            .find_map(|line| line.strip_prefix("Uid:"))
            .and_then(|ids| ids.split_ascii_whitespace().nth(1)?.parse().ok())
            .ok_or_else(malformed)?;
        crate::endpoint::check_uid(user, nix::unistd::geteuid().as_raw())?;
        // Start times count from boot, so a restart could repeat one.
        let boot = std::fs::read_to_string("/proc/sys/kernel/random/boot_id")?;
        Ok(Some(format!("{}:{ticks}", boot.trim())))
    }

    /// Wait until the listener has a caller or the stream has bytes or EOF.
    pub(in super::super) fn wait(
        listener: &Listener,
        stream: Option<&Stream>,
        timeout: Duration,
    ) -> Result<(bool, bool)> {
        let mut descriptors = vec![PollFd::new(listener.as_fd(), PollFlags::POLLIN)];
        descriptors.extend(stream.map(|stream| PollFd::new(stream.as_fd(), PollFlags::POLLIN)));
        ready(&mut descriptors, timeout)?;
        let set = |index: usize| {
            descriptors
                .get(index)
                .and_then(PollFd::revents)
                .is_some_and(|events| !events.is_empty())
        };
        Ok((set(0), set(1)))
    }

    /// Wait until the stream has bytes or EOF. False may precede the timeout.
    pub(in super::super) fn readable(stream: &Stream, timeout: Duration) -> Result<bool> {
        ready(
            &mut [PollFd::new(stream.as_fd(), PollFlags::POLLIN)],
            timeout,
        )
    }

    fn ready(descriptors: &mut [PollFd<'_>], timeout: Duration) -> Result<bool> {
        let millis = i32::try_from(timeout.as_nanos().div_ceil(1_000_000)).unwrap_or(i32::MAX);
        match poll(
            descriptors,
            PollTimeout::try_from(millis).unwrap_or(PollTimeout::MAX),
        ) {
            Ok(count) => Ok(count > 0),
            Err(Errno::EINTR) => Ok(false),
            Err(error) => Err(io::Error::from(error).into()),
        }
    }

    /// Surface a delayed write failure, such as a full disk. This is `fsync`
    /// rather than macOS's `F_FULLFSYNC`: no helper survives a power loss, so
    /// the record does not have to either.
    pub(in super::super) fn sync(file: &File) -> io::Result<()> {
        Ok(rustix::fs::fsync(file)?)
    }

    /// Rename a complete file into place, failing if the name is taken.
    pub(in super::super) fn publish(staged: &Path, path: &Path) -> io::Result<()> {
        use rustix::fs::{CWD, RenameFlags, renameat_with};
        Ok(renameat_with(
            CWD,
            staged,
            CWD,
            path,
            RenameFlags::NOREPLACE,
        )?)
    }
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
mod refused {
    use super::super::Result;
    use crate::{
        Error,
        net::{Listener, Stream},
    };
    use std::{fs::File, io, path::Path, time::Duration};

    pub(in super::super) fn started(_: u32) -> Result<Option<String>> {
        Err(Error::Unsupported.into())
    }

    pub(in super::super) fn wait(
        _: &Listener,
        _: Option<&Stream>,
        _: Duration,
    ) -> Result<(bool, bool)> {
        Err(Error::Unsupported.into())
    }

    pub(in super::super) fn readable(_: &Stream, _: Duration) -> Result<bool> {
        Err(Error::Unsupported.into())
    }

    pub(in super::super) fn sync(_: &File) -> io::Result<()> {
        Err(io::ErrorKind::Unsupported.into())
    }

    pub(in super::super) fn publish(_: &Path, _: &Path) -> io::Result<()> {
        Err(io::ErrorKind::Unsupported.into())
    }
}
