//! Process groups (Unix) and job objects (Windows) that own every process a
//! run starts, report the ones still alive after the program exits and stop
//! them.
//!
//! A process that starts its own session on Unix leaves the group and is not
//! seen; job objects on Windows keep every descendant.

use serde::Serialize;

/// A process still running after the program it belongs to exited.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub(crate) struct Leftover {
    pub(crate) pid: u32,
    pub(crate) command: String,
}

/// The owner of a run's processes.
#[derive(Debug)]
pub(crate) struct Group {
    #[cfg(unix)]
    pgid: i32,
    #[cfg(windows)]
    job: windows_job::Job,
}

impl Group {
    /// The owner of child `pid`'s processes: on Unix the process group it
    /// leads (started with `process_group(0)` or `setsid`), on Windows a job
    /// object holding it and its later descendants.
    pub(crate) fn of(pid: u32) -> crate::error::Result<Self> {
        #[cfg(unix)]
        {
            Ok(Self {
                pgid: i32::try_from(pid).unwrap_or(i32::MAX),
            })
        }
        #[cfg(windows)]
        {
            Ok(Self {
                job: windows_job::Job::assign(pid)?,
            })
        }
    }
    /// Sends `signal` to every process in the group.
    #[cfg(unix)]
    pub(crate) fn signal(&self, signal: i32) -> bool {
        // SAFETY: killpg on a group this run created; no memory is shared.
        unsafe { libc::killpg(self.pgid, signal) == 0 }
    }
    /// Processes of the group that are still running.
    pub(crate) fn leftovers(&self) -> Vec<Leftover> {
        #[cfg(unix)]
        {
            // SAFETY: signal 0 only checks that a process of the group exists.
            if unsafe { libc::killpg(self.pgid, 0) } != 0 {
                return Vec::new();
            }
            let Ok(output) = std::process::Command::new("ps")
                .args(["-A", "-o", "pid=,pgid=,stat=,comm="])
                .output()
            else {
                return vec![Leftover {
                    pid: 0,
                    command: "unknown (ps unavailable)".into(),
                }];
            };
            String::from_utf8_lossy(&output.stdout)
                .lines()
                .filter_map(|line| {
                    let mut fields = line.split_whitespace();
                    let pid: u32 = fields.next()?.parse().ok()?;
                    let pgid: i32 = fields.next()?.parse().ok()?;
                    let stat = fields.next()?;
                    let command: Vec<&str> = fields.collect();
                    // Zombies already exited; their parent has yet to reap them.
                    (pgid == self.pgid && !stat.starts_with('Z')).then(|| Leftover {
                        pid,
                        command: command.join(" "),
                    })
                })
                .collect()
        }
        #[cfg(windows)]
        {
            self.job.processes()
        }
    }
    /// Stops every process of the group.
    pub(crate) fn kill(&self) {
        #[cfg(unix)]
        {
            self.signal(libc::SIGKILL);
        }
        #[cfg(windows)]
        {
            self.job.terminate();
        }
    }
}

#[cfg(windows)]
mod windows_job {
    use super::Leftover;
    use crate::error::{Error, Result};
    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JOBOBJECT_BASIC_PROCESS_ID_LIST,
        JobObjectBasicProcessIdList, QueryInformationJobObject, TerminateJobObject,
    };
    use windows_sys::Win32::System::Threading::{
        OpenProcess, PROCESS_SET_QUOTA, PROCESS_TERMINATE,
    };

    #[derive(Debug)]
    pub(super) struct Job(HANDLE);
    // SAFETY: a job handle may be used from any thread.
    unsafe impl Send for Job {}
    // SAFETY: the job APIs used here are thread-safe.
    unsafe impl Sync for Job {}

    impl Job {
        pub(super) fn assign(pid: u32) -> Result<Self> {
            // SAFETY: creates an unnamed job with default security.
            let job = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
            if job.is_null() {
                return Err(Error::new(
                    "PROCESS_GROUP",
                    "Cannot create a job object for the run",
                ));
            }
            let job = Self(job);
            // SAFETY: opens the child this run started, by its PID.
            let process = unsafe { OpenProcess(PROCESS_SET_QUOTA | PROCESS_TERMINATE, 0, pid) };
            if process.is_null() {
                return Err(Error::new(
                    "PROCESS_GROUP",
                    "Cannot open the started process",
                ));
            }
            // SAFETY: both handles are valid; the process handle is closed after.
            let assigned = unsafe { AssignProcessToJobObject(job.0, process) };
            // SAFETY: closes the handle opened above.
            unsafe { CloseHandle(process) };
            if assigned == 0 {
                return Err(Error::new(
                    "PROCESS_GROUP",
                    "Cannot assign the started process to its job object",
                ));
            }
            Ok(job)
        }
        pub(super) fn processes(&self) -> Vec<Leftover> {
            #[repr(C)]
            struct List {
                header: JOBOBJECT_BASIC_PROCESS_ID_LIST,
                more: [usize; 63],
            }
            // SAFETY: a zeroed list is a valid output buffer.
            let mut list: List = unsafe { std::mem::zeroed() };
            // SAFETY: the buffer and its size describe `list`.
            let ok = unsafe {
                QueryInformationJobObject(
                    self.0,
                    JobObjectBasicProcessIdList,
                    (&raw mut list).cast(),
                    u32::try_from(std::mem::size_of::<List>()).unwrap_or(u32::MAX),
                    std::ptr::null_mut(),
                )
            };
            if ok == 0 {
                return Vec::new();
            }
            let count = list.header.NumberOfProcessIdsInList as usize;
            let first = list.header.ProcessIdList[0];
            std::iter::once(first)
                .chain(list.more.iter().copied())
                .take(count.min(64))
                .map(|pid| Leftover {
                    pid: u32::try_from(pid).unwrap_or(0),
                    command: String::new(),
                })
                .collect()
        }
        pub(super) fn terminate(&self) {
            // SAFETY: terminates the processes of this run's job.
            unsafe { TerminateJobObject(self.0, 1) };
        }
    }
    impl Drop for Job {
        fn drop(&mut self) {
            // SAFETY: closes the job handle this value owns.
            unsafe { CloseHandle(self.0) };
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::process::CommandExt;

    #[test]
    fn reports_and_stops_leftover_processes() {
        let mut child = std::process::Command::new("/bin/sh")
            .args(["-c", "sleep 30 & exit 0"])
            .process_group(0)
            .spawn()
            .unwrap();
        let pgid = child.id();
        child.wait().unwrap();
        let group = Group::of(pgid).unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        let mut leftovers = group.leftovers();
        while leftovers.is_empty() && std::time::Instant::now() < deadline {
            std::thread::yield_now();
            leftovers = group.leftovers();
        }
        assert!(
            leftovers.iter().any(|l| l.command.contains("sleep")),
            "{leftovers:?}"
        );
        group.kill();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !group.leftovers().is_empty() && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(group.leftovers().is_empty());
    }
}
