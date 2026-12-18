//! macOS native process birth, group membership and guarded signaling.

use super::model::Native;
use canonic_hub_foundation::{Error, Result};

/// Returns when any of `pids` exits, or after `interval`. Waking is only a
/// hint: callers observe each process again, so a reused or vanished ID, or a
/// kernel queue that cannot be created, costs at most the interval.
/// Returns whether an exit, rather than the interval, ended the wait.
#[cfg(unix)]
#[expect(
    clippy::must_use_candidate,
    reason = "waiting is useful even when the caller ignores the exit hint"
)]
pub fn wait_exit(pids: &[u32], interval: std::time::Duration) -> bool {
    #[cfg(not(target_os = "macos"))]
    let _ = pids;
    #[cfg(target_os = "macos")]
    if !pids.is_empty()
        && let Ok(exited) = exit_events(pids, interval)
    {
        return exited;
    }
    std::thread::sleep(interval);
    false
}

#[cfg(target_os = "macos")]
fn exit_events(pids: &[u32], interval: std::time::Duration) -> nix::Result<bool> {
    use nix::sys::event::{EvFlags, EventFilter, FilterFlag, KEvent, Kqueue};
    let queue = Kqueue::new()?;
    let changes: Vec<KEvent> = pids
        .iter()
        .map(|pid| {
            KEvent::new(
                *pid as usize,
                EventFilter::EVFILT_PROC,
                EvFlags::EV_ADD | EvFlags::EV_ONESHOT | EvFlags::EV_RECEIPT,
                FilterFlag::NOTE_EXIT,
                0,
                0,
            )
        })
        .collect();
    // With EV_RECEIPT every change reports back; a process already gone
    // reports ESRCH, which is an exit too.
    let mut receipts = vec![
        KEvent::new(
            0,
            EventFilter::EVFILT_PROC,
            EvFlags::empty(),
            FilterFlag::empty(),
            0,
            0
        );
        changes.len()
    ];
    let received = queue.kevent(
        &changes,
        &mut receipts,
        Some(timespec(std::time::Duration::ZERO)),
    )?;
    if receipts[..received].iter().any(|event| event.data() != 0) {
        return Ok(true);
    }
    let mut events = [KEvent::new(
        0,
        EventFilter::EVFILT_PROC,
        EvFlags::empty(),
        FilterFlag::empty(),
        0,
        0,
    )];
    Ok(queue.kevent(&[], &mut events, Some(timespec(interval)))? > 0)
}

/// A watch on one directory's entries, so a waiter wakes when a file is
/// renamed into it. Register it before reading what it watches; a change
/// after registration is never missed.
#[cfg(target_os = "macos")]
pub struct DirectoryWatch {
    queue: nix::sys::event::Kqueue,
    _directory: std::fs::File,
}

/// Other hosts have no directory watch, so callers always poll there.
#[cfg(all(unix, not(target_os = "macos")))]
pub enum DirectoryWatch {}

#[cfg(unix)]
impl DirectoryWatch {
    /// `None` when the directory cannot be watched; callers then poll.
    #[must_use]
    pub fn new(directory: &std::path::Path) -> Option<Self> {
        #[cfg(target_os = "macos")]
        {
            use nix::sys::event::{EvFlags, EventFilter, FilterFlag, KEvent, Kqueue};
            use std::os::fd::AsRawFd;
            let file = std::fs::File::open(directory).ok()?;
            let queue = Kqueue::new().ok()?;
            let change = KEvent::new(
                usize::try_from(file.as_raw_fd()).ok()?,
                EventFilter::EVFILT_VNODE,
                EvFlags::EV_ADD | EvFlags::EV_CLEAR,
                FilterFlag::NOTE_WRITE,
                0,
                0,
            );
            queue
                .kevent(
                    &[change],
                    &mut [],
                    Some(timespec(std::time::Duration::ZERO)),
                )
                .ok()?;
            Some(Self {
                queue,
                _directory: file,
            })
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = directory;
            None
        }
    }

    /// Returns when the directory's entries changed since the last wait, or
    /// after `interval`, and whether a change ended it.
    #[cfg(target_os = "macos")]
    #[expect(
        clippy::must_use_candidate,
        reason = "waiting is useful even when the caller ignores the change hint"
    )]
    pub fn wait(&self, interval: std::time::Duration) -> bool {
        use nix::sys::event::{EvFlags, EventFilter, FilterFlag, KEvent};
        let mut events = [KEvent::new(
            0,
            EventFilter::EVFILT_VNODE,
            EvFlags::empty(),
            FilterFlag::empty(),
            0,
            0,
        )];
        if let Ok(received) = self
            .queue
            .kevent(&[], &mut events, Some(timespec(interval)))
        {
            return received > 0;
        }
        std::thread::sleep(interval);
        false
    }

    #[cfg(not(target_os = "macos"))]
    #[must_use]
    pub fn wait(&self, _interval: std::time::Duration) -> bool {
        match *self {}
    }
}

#[cfg(target_os = "macos")]
fn timespec(time: std::time::Duration) -> nix::libc::timespec {
    nix::libc::timespec {
        tv_sec: nix::libc::time_t::try_from(time.as_secs()).unwrap_or(nix::libc::time_t::MAX),
        tv_nsec: nix::libc::c_long::from(time.subsec_nanos()),
    }
}

pub fn supported() -> Result<()> {
    if cfg!(target_os = "macos") {
        Ok(())
    } else {
        Err(Error::new(
            "runtime_platform",
            "process runtime native acceptance requires macOS",
        ))
    }
}

#[cfg(target_os = "macos")]
fn info(pid: u32) -> Result<Option<libproc::bsd_info::BSDInfo>> {
    use nix::{errno::Errno, sys::signal::kill, unistd::Pid};
    if pid == 0 {
        return Ok(None);
    }
    let raw = i32::try_from(pid).map_err(|_| Error::new("process_identity", "invalid PID"))?;
    Errno::set_raw(0);
    match libproc::proc_pid::pidinfo(raw, 0) {
        Ok(info) => Ok(Some(info)),
        Err(error) => {
            // The liveness probe can replace errno. Keep the observation's
            // errno so member enumeration can recognize an unreadable process.
            let errno = std::io::Error::last_os_error().raw_os_error();
            if errno == Some(Errno::ESRCH as i32)
                || kill(Pid::from_raw(raw), None) == Err(Errno::ESRCH)
            {
                return Ok(None);
            }
            let mut error = Error::new(
                "process_observation",
                format!("native process {pid}: {error}"),
            );
            error
                .context
                .insert("errno".into(), serde_json::json!(errno));
            Err(error)
        }
    }
}

/// A listed group, child, session or terminal member, or `None` when it is
/// gone or macOS refuses to describe it.
///
/// macOS refuses `proc_pidinfo` for processes running with another user's
/// rights, such as setuid programs (`ps`, `top`) that installers start. Their
/// start time cannot be read, so Hub cannot verify them for an individual
/// signal: they are left out of member lists rather than failing supervision.
/// A signal to a verified leader of their own process group still reaches
/// them; a member Hub already knew that becomes unreadable stays watched
/// through [`observe`].
#[cfg(target_os = "macos")]
fn member_info(pid: u32) -> Result<Option<libproc::bsd_info::BSDInfo>> {
    nix::errno::Errno::set_raw(0);
    match info(pid) {
        Err(error)
            if error.code == "process_observation"
                && error
                    .context
                    .get("errno")
                    .and_then(serde_json::Value::as_i64)
                    == Some(i64::from(nix::errno::Errno::EPERM as i32)) =>
        {
            Ok(None)
        }
        other => other,
    }
}

/// `pid N (program)` for diagnostics; the name is omitted when unavailable.
#[cfg(unix)]
#[must_use]
pub fn describe(pid: u32) -> String {
    #[cfg(target_os = "macos")]
    if let Ok(raw) = i32::try_from(pid)
        && let Ok(name) = libproc::proc_pid::name(raw)
        && !name.is_empty()
    {
        return format!("pid {pid} ({name})");
    }
    format!("pid {pid}")
}

/// What `ps` shows about a verified live process, for diagnostics only.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Seen {
    pub parent: u32,
    pub command: String,
    /// The controlling terminal's device name, such as `ttys004`.
    pub terminal: Option<String>,
}

/// The parent, program name and terminal of `saved` while it runs under its
/// saved birth. `None` once it exited, including an exited process its parent
/// has not reaped (`<defunct>` in `ps`), or when macOS refuses to describe it.
pub fn seen(saved: &Native) -> Result<Option<Seen>> {
    #[cfg(target_os = "macos")]
    {
        let Some(i) = living(saved, member_info(saved.pid)?) else {
            return Ok(None);
        };
        let command = i32::try_from(saved.pid)
            .ok()
            .and_then(|raw| libproc::proc_pid::name(raw).ok())
            .filter(|name| !name.is_empty())
            .unwrap_or_else(|| "?".into());
        Ok(Some(Seen {
            parent: i.pbi_ppid,
            command,
            terminal: terminal_name(i.e_tdev),
        }))
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = saved;
        supported()?;
        Ok(None)
    }
}

/// The `/dev` name of terminal device `device`. Pseudo-terminals, which
/// every Hub shell uses, are found directly by their unit number.
#[cfg(target_os = "macos")]
fn terminal_name(device: u32) -> Option<String> {
    use std::os::unix::fs::{FileTypeExt, MetadataExt};
    if device == u32::MAX {
        return None;
    }
    let matches = |path: &std::path::Path| {
        std::fs::metadata(path)
            .is_ok_and(|meta| meta.file_type().is_char_device() && meta.rdev() == u64::from(device))
    };
    let pty = format!("ttys{:03}", device & 0x00ff_ffff);
    if matches(&std::path::Path::new("/dev").join(&pty)) {
        return Some(pty);
    }
    std::fs::read_dir("/dev").ok()?.flatten().find_map(|entry| {
        let name = entry.file_name().into_string().ok()?;
        (name.starts_with("tty") && matches(&entry.path())).then_some(name)
    })
}

pub fn identity(pid: u32) -> Result<Option<Native>> {
    #[cfg(target_os = "macos")]
    return Ok(info(pid)?.map(|i| Native {
        pid,
        birth_seconds: i.pbi_start_tvsec,
        birth_micros: i.pbi_start_tvusec,
    }));
    #[cfg(not(target_os = "macos"))]
    {
        let _ = pid;
        supported()?;
        Ok(None)
    }
}

pub fn matches(saved: &Native) -> Result<bool> {
    Ok(identity(saved.pid)?.as_ref() == Some(saved))
}

/// A caller's birth-checked ancestry, nearest first.
#[cfg(unix)]
pub struct Ancestry {
    /// Every process verified so far; each is an ancestor of the start.
    pub processes: Vec<Native>,
    /// Why the walk ended before reaching launchd, such as an ancestor that
    /// runs as another user (`/usr/bin/login` above a Terminal session) and
    /// cannot be read. `None` when the chain is complete.
    pub stopped: Option<Error>,
}

/// Birth-checked ancestry, nearest first, bounded independently of the process
/// table. A walk that cannot continue keeps the processes it already verified:
/// they remain ancestors whatever lies above them.
#[cfg(unix)]
#[must_use]
pub fn ancestry(start: &Native) -> Ancestry {
    let mut processes = Vec::new();
    let stopped = walk(start, &mut processes).err();
    Ancestry { processes, stopped }
}

/// Pushes each verified ancestor of `start` onto `result`, nearest first.
#[cfg(unix)]
fn walk(start: &Native, result: &mut Vec<Native>) -> Result<()> {
    #[cfg(target_os = "macos")]
    {
        let mut current = start.clone();
        for _ in 0..128 {
            let Some(before) = info(current.pid)? else {
                return Err(Error::new(
                    "process_identity",
                    "caller ancestry disappeared",
                ));
            };
            if before.pbi_status == 5
                || before.pbi_start_tvsec != current.birth_seconds
                || before.pbi_start_tvusec != current.birth_micros
                || result.contains(&current)
            {
                return Err(Error::new("process_identity", "caller ancestry changed"));
            }
            if before.pbi_ppid <= 1 {
                result.push(current);
                return Ok(());
            }
            // Keep the current verified process even when its parent belongs
            // to another user and cannot be inspected. Callers may need only
            // a nearer Hub launcher, not the rest of the chain above it.
            let parent = identity(before.pbi_ppid);
            let after = info(current.pid)?;
            // Recheck `current` before recording it, so a process that
            // changed while its parent was read is never treated as verified.
            if after.is_none_or(|after| after.pbi_ppid != before.pbi_ppid) || !matches(&current)? {
                return Err(Error::new("process_identity", "caller parent changed"));
            }
            result.push(current);
            current = parent?
                .ok_or_else(|| Error::new("process_identity", "caller parent disappeared"))?;
        }
        Err(Error::new(
            "process_capacity",
            "caller ancestry exceeds 128 processes",
        ))
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (start, result);
        supported()
    }
}

/// The observation of `saved` while it is alive under its saved birth.
#[cfg(target_os = "macos")]
fn living(
    saved: &Native,
    observed: Option<libproc::bsd_info::BSDInfo>,
) -> Option<libproc::bsd_info::BSDInfo> {
    observed.filter(|i| {
        i.pbi_status != 5
            && i.pbi_start_tvsec == saved.birth_seconds
            && i.pbi_start_tvusec == saved.birth_micros
    })
}

pub fn running(saved: &Native) -> Result<bool> {
    #[cfg(target_os = "macos")]
    return Ok(living(saved, info(saved.pid)?).is_some());
    #[cfg(not(target_os = "macos"))]
    matches(saved)
}

/// What one probe shows about a supervised process.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Observation {
    /// Alive under its saved birth.
    Running,
    /// Exited, reaped, or its PID now belongs to a later process.
    Gone,
    /// Alive, but macOS refuses to describe it, because it started a setuid
    /// program such as `ps` or `top`: its birth can no longer be checked, so
    /// it must not be signaled individually, nor counted as gone.
    #[cfg(target_os = "macos")]
    Unreadable,
}

/// Observes a supervised process, distinguishing unreadable macOS processes from exits.
pub fn observe(saved: &Native) -> Result<Observation> {
    #[cfg(target_os = "macos")]
    {
        nix::errno::Errno::set_raw(0);
        match info(saved.pid) {
            Ok(observed) => Ok(if living(saved, observed).is_some() {
                Observation::Running
            } else {
                Observation::Gone
            }),
            // `info` reports an exited process as `None`; EPERM means alive.
            Err(error)
                if error
                    .context
                    .get("errno")
                    .and_then(serde_json::Value::as_i64)
                    == Some(i64::from(nix::errno::Errno::EPERM as i32)) =>
            {
                Ok(Observation::Unreadable)
            }
            Err(error) => Err(error),
        }
    }
    #[cfg(not(target_os = "macos"))]
    Ok(if matches(saved)? {
        Observation::Running
    } else {
        Observation::Gone
    })
}

/// Whether a supervised member still runs under its saved birth and can be
/// verified. A member that macOS now refuses to describe, because it started
/// a setuid program, is not; callers that must not lose sight of it use
/// [`observe`]. Use [`running`] where an unreadable process must remain an error.
#[cfg(unix)]
pub fn member_running(saved: &Native) -> Result<bool> {
    Ok(observe(saved)? == Observation::Running)
}

/// Readable live children of a parent that macOS refuses to describe. Its
/// birth cannot be checked, so a reused PID could list a stranger's
/// children: callers keep them as observations, never as signal authority.
#[cfg(target_os = "macos")]
pub fn unverified_children(parent: &Native) -> Result<Vec<Native>> {
    nix::errno::Errno::set_raw(0);
    let pids =
        match libproc::processes::pids_by_type(libproc::processes::ProcFilter::ByParentProcess {
            ppid: parent.pid,
        }) {
            Ok(pids) => pids,
            Err(error) if error.raw_os_error() == Some(3) => return Ok(Vec::new()),
            Err(error) => return Err(error.into()),
        };
    let mut children = Vec::new();
    for pid in pids {
        if let Some(i) = member_info(pid)?
            && i.pbi_ppid == parent.pid
            && i.pbi_status != 5
        {
            children.push(Native {
                pid,
                birth_seconds: i.pbi_start_tvsec,
                birth_micros: i.pbi_start_tvusec,
            });
        }
    }
    Ok(children)
}

/// One native snapshot distinguishes live membership from exit/PID reuse.
#[cfg(unix)]
pub fn group_membership(saved: &Native, group: u32) -> Result<Option<bool>> {
    #[cfg(target_os = "macos")]
    return Ok(living(saved, info(saved.pid)?).map(|i| i.pbi_pgid == group));
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (saved, group);
        supported()?;
        Ok(None)
    }
}

/// [`group_membership`] for a supervised member, with `None` when macOS now
/// refuses to describe it, as for [`member_running`].
#[cfg(unix)]
pub fn member_group_membership(saved: &Native, group: u32) -> Result<Option<bool>> {
    #[cfg(target_os = "macos")]
    return Ok(living(saved, member_info(saved.pid)?).map(|i| i.pbi_pgid == group));
    #[cfg(not(target_os = "macos"))]
    group_membership(saved, group)
}

#[cfg(unix)]
pub fn group(pid: u32) -> Result<Vec<Native>> {
    #[cfg(target_os = "macos")]
    {
        // libproc consults errno on valid empty results; previous probes must
        // not turn empty membership into stale ENOENT/ESRCH failures.
        nix::errno::Errno::set_raw(0);
        let pids =
            match libproc::processes::pids_by_type(libproc::processes::ProcFilter::ByProgramGroup {
                pgrpid: pid,
            }) {
                Ok(pids) => pids,
                Err(error) if error.raw_os_error() == Some(3) => Vec::new(),
                Err(error) => return Err(error.into()),
            };
        if pids.len() > 4096 {
            return Err(Error::new(
                "process_capacity",
                "process group exceeds 4096 members",
            ));
        }
        let mut result = Vec::new();
        for pid in pids {
            if let Some(i) = member_info(pid)?
                && i.pbi_status != 5
            {
                result.push(Native {
                    pid,
                    birth_seconds: i.pbi_start_tvsec,
                    birth_micros: i.pbi_start_tvusec,
                });
            }
        }
        result.sort_by_key(|member| member.pid);
        Ok(result)
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = pid;
        supported()?;
        Ok(Vec::new())
    }
}

/// Live processes whose controlling terminal is the given device.
///
/// A shell's background jobs keep their terminal after the shell exits and they
/// are reparented, so a private PTY's device attributes them to that shell.
#[cfg(unix)]
pub fn on_terminal(device: u32) -> Result<Vec<Native>> {
    #[cfg(target_os = "macos")]
    {
        nix::errno::Errno::set_raw(0);
        let pids = match libproc::processes::pids_by_type(libproc::processes::ProcFilter::ByTTY {
            tty: device,
        }) {
            Ok(pids) => pids,
            Err(error) if error.raw_os_error() == Some(3) => Vec::new(),
            Err(error) => return Err(error.into()),
        };
        if pids.len() > 4096 {
            return Err(Error::new(
                "process_capacity",
                "terminal exceeds 4096 processes",
            ));
        }
        let mut result = Vec::new();
        for pid in pids {
            if let Some(i) = member_info(pid)?
                && i.pbi_status != 5
                && i.e_tdev == device
            {
                result.push(Native {
                    pid,
                    birth_seconds: i.pbi_start_tvsec,
                    birth_micros: i.pbi_start_tvusec,
                });
            }
        }
        Ok(result)
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = device;
        supported()?;
        Ok(Vec::new())
    }
}

/// Live processes in the session led by `leader`, found by one full process sweep.
///
/// When a terminal's session leader exits, macOS revokes the terminal and its
/// background jobs are reparented, but they keep their session ID, which is not
/// reused while the session has members.
#[cfg(unix)]
pub fn session(leader: u32) -> Result<Vec<Native>> {
    #[cfg(target_os = "macos")]
    {
        nix::errno::Errno::set_raw(0);
        let pids = libproc::processes::pids_by_type(libproc::processes::ProcFilter::All)?;
        let leader = nix::unistd::Pid::from_raw(
            i32::try_from(leader).map_err(|_| Error::new("process_identity", "invalid PID"))?,
        );
        let mut result = Vec::new();
        for pid in pids {
            let Ok(raw) = i32::try_from(pid) else {
                continue;
            };
            if raw <= 1 || nix::unistd::getsid(Some(nix::unistd::Pid::from_raw(raw))) != Ok(leader)
            {
                continue;
            }
            if let Some(i) = member_info(pid)?
                && i.pbi_status != 5
            {
                result.push(Native {
                    pid,
                    birth_seconds: i.pbi_start_tvsec,
                    birth_micros: i.pbi_start_tvusec,
                });
            }
            if result.len() > 4096 {
                return Err(Error::new(
                    "process_capacity",
                    "session exceeds 4096 processes",
                ));
            }
        }
        Ok(result)
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = leader;
        supported()?;
        Ok(Vec::new())
    }
}

/// Live children of a supervised member; none once the member has exited or
/// become unreadable, as for [`member_running`].
pub fn children(parent: &Native) -> Result<Vec<Native>> {
    #[cfg(target_os = "macos")]
    {
        if !member_running(parent)? {
            return Ok(Vec::new());
        }
        nix::errno::Errno::set_raw(0);
        let pids = match libproc::processes::pids_by_type(
            libproc::processes::ProcFilter::ByParentProcess { ppid: parent.pid },
        ) {
            Ok(pids) => pids,
            Err(error) if error.raw_os_error() == Some(3) => return Ok(Vec::new()),
            Err(error) => return Err(error.into()),
        };
        let mut children = Vec::new();
        for pid in pids {
            if let Some(i) = member_info(pid)?
                && i.pbi_ppid == parent.pid
                && i.pbi_status != 5
            {
                children.push(Native {
                    pid,
                    birth_seconds: i.pbi_start_tvsec,
                    birth_micros: i.pbi_start_tvusec,
                });
            }
        }
        if !member_running(parent)? {
            return Ok(Vec::new());
        }
        Ok(children)
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = parent;
        supported()?;
        Ok(Vec::new())
    }
}

#[derive(Clone, Copy)]
enum Delivery {
    Terminate,
    Kill,
    #[cfg(unix)]
    Hangup,
}

pub fn signal(saved: &Native, force: bool, whole_group: bool) -> Result<()> {
    deliver(
        saved,
        if force {
            Delivery::Kill
        } else {
            Delivery::Terminate
        },
        whole_group,
    )
}

/// Whether this exact birth is running as a terminal session leader: it leads
/// its own session and group and holds a controlling terminal, as the shell
/// Hub's terminal helper starts does. A guard's ordinary service never does.
#[cfg(unix)]
pub fn leads_terminal_session(saved: &Native) -> Result<bool> {
    #[cfg(target_os = "macos")]
    {
        let raw = nix::unistd::Pid::from_raw(
            i32::try_from(saved.pid).map_err(|_| Error::new("process_identity", "invalid PID"))?,
        );
        Ok(identity(saved.pid)?.as_ref() == Some(saved)
            && nix::unistd::getsid(Some(raw)) == Ok(raw)
            && info(saved.pid)?.is_some_and(|i| i.pbi_pgid == saved.pid && i.e_tdev != u32::MAX))
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = saved;
        supported()?;
        Ok(false)
    }
}

/// Hangs up a verified terminal session leader's process group, as a closed terminal does.
#[cfg(unix)]
pub fn hangup(saved: &Native) -> Result<()> {
    deliver(saved, Delivery::Hangup, true)
}

/// Without Unix signals there is nothing to deliver; the birth check refuses
/// on hosts without native identities.
#[cfg(not(unix))]
fn deliver(saved: &Native, _delivery: Delivery, _whole_group: bool) -> Result<()> {
    identity(saved.pid).map(drop)
}

#[cfg(unix)]
fn deliver(saved: &Native, delivery: Delivery, whole_group: bool) -> Result<()> {
    use nix::{
        sys::signal::{Signal, kill, killpg},
        unistd::Pid,
    };
    let Some(current) = identity(saved.pid)? else {
        return Ok(());
    };
    if current != *saved {
        return Err(Error::new(
            "process_identity",
            "process birth no longer matches its receipt",
        ));
    }
    #[cfg(target_os = "macos")]
    if whole_group && info(saved.pid)?.is_none_or(|i| i.pbi_pgid != saved.pid) {
        return Err(Error::new(
            "process_identity",
            "group anchor is no longer its process-group leader",
        ));
    }
    let pid = Pid::from_raw(
        i32::try_from(saved.pid).map_err(|_| Error::new("process_identity", "invalid PID"))?,
    );
    let signal = match delivery {
        Delivery::Kill => Signal::SIGKILL,
        Delivery::Terminate => Signal::SIGTERM,
        Delivery::Hangup => Signal::SIGHUP,
    };
    let outcome = if whole_group {
        killpg(pid, signal)
    } else {
        kill(pid, signal)
    };
    match outcome {
        Ok(()) | Err(nix::errno::Errno::ESRCH) => Ok(()),
        Err(_) => Err(Error::new(
            "process_signal",
            "verified process could not be signaled",
        )),
    }
}

/// Test fixtures for processes macOS refuses to describe.
#[cfg(all(any(test, feature = "test-support"), target_os = "macos"))]
pub mod fixtures {
    use super::{Native, identity, running};
    use std::{
        process::{Child, Command, Stdio},
        time::{Duration, Instant},
    };

    /// A shell child captured while readable that then execs setuid `top`,
    /// as a shell does for `ps`: same PID and birth, no longer readable.
    /// Dropping it kills and reaps the child, also when an assertion fails.
    pub struct SetuidMember {
        child: Child,
        pub identity: Native,
    }

    impl SetuidMember {
        /// # Panics
        /// Panics if the shell cannot start or be identified, or `top` does
        /// not become unreadable within ten seconds.
        #[must_use]
        pub fn start() -> Self {
            // `read` holds the shell until its identity is captured; closing
            // stdin releases it to exec `top`.
            let mut child = Command::new("/bin/sh")
                .args(["-c", "read _; exec /usr/bin/top -l 0 -s 1"])
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .expect("start the setuid fixture shell");
            let stdin = child.stdin.take();
            let mut member = Self {
                identity: Native {
                    pid: child.id(),
                    birth_seconds: 0,
                    birth_micros: 0,
                },
                child,
            };
            member.identity = identity(member.child.id())
                .expect("read the waiting shell")
                .expect("the shell waits for stdin before exec");
            drop(stdin);
            let deadline = Instant::now() + Duration::from_secs(10);
            while running(&member.identity).is_ok() {
                assert!(Instant::now() < deadline, "top never became unreadable");
                std::thread::sleep(Duration::from_millis(20));
            }
            member
        }
    }

    impl Drop for SetuidMember {
        fn drop(&mut self) {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

#[cfg(test)]
#[cfg(target_os = "macos")]
mod tests {
    use super::{
        Observation, ancestry, children, group_membership, identity, member_group_membership,
        member_running, observe, running, seen, unverified_children, wait_exit,
    };
    use std::time::{Duration, Instant};

    #[test]
    fn a_directory_watch_wakes_on_a_renamed_entry_and_otherwise_after_the_interval() {
        let temp = tempfile::tempdir().unwrap();
        let watch = super::DirectoryWatch::new(temp.path()).expect("watchable folder");
        let started = Instant::now();
        assert!(!watch.wait(Duration::from_millis(100)), "no change");
        assert!(started.elapsed() >= Duration::from_millis(100));
        let folder = temp.path().to_owned();
        let writer = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(50));
            std::fs::write(folder.join("report.json.pending"), b"{}").unwrap();
            std::fs::rename(
                folder.join("report.json.pending"),
                folder.join("report.json"),
            )
            .unwrap();
        });
        let started = Instant::now();
        assert!(watch.wait(Duration::from_secs(20)), "the rename wakes it");
        assert!(started.elapsed() < Duration::from_secs(10));
        writer.join().unwrap();
        assert!(super::DirectoryWatch::new(&temp.path().join("missing")).is_none());
    }

    #[test]
    fn waiting_for_exits_returns_when_a_process_exits_and_otherwise_after_the_interval() {
        let mut child = std::process::Command::new("/bin/sleep")
            .arg("0.2")
            .spawn()
            .unwrap();
        let started = Instant::now();
        wait_exit(&[child.id()], Duration::from_secs(20));
        assert!(started.elapsed() < Duration::from_secs(10), "woke on exit");
        child.wait().unwrap();
        // A reaped process is gone: the wait returns at once rather than spinning
        // on nothing or waiting out the interval.
        let started = Instant::now();
        wait_exit(&[child.id()], Duration::from_secs(20));
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "gone returns at once"
        );
        let started = Instant::now();
        wait_exit(&[std::process::id()], Duration::from_millis(200));
        assert!(
            started.elapsed() >= Duration::from_millis(200),
            "a running process waits"
        );
        let started = Instant::now();
        wait_exit(&[], Duration::from_millis(100));
        assert!(
            started.elapsed() >= Duration::from_millis(100),
            "nothing to wait on sleeps"
        );
    }

    #[test]
    fn a_member_that_execs_a_setuid_program_is_observed_as_unreadable_until_it_exits() {
        let fixture = super::fixtures::SetuidMember::start();
        let member = fixture.identity.clone();
        // Strict checks keep refusing it; supervision sees it as alive but
        // unverifiable, never as gone and never as a verified member.
        assert_eq!(running(&member).unwrap_err().code, "process_observation");
        assert!(group_membership(&member, member.pid).is_err());
        assert_eq!(observe(&member).unwrap(), Observation::Unreadable);
        assert!(!member_running(&member).unwrap());
        assert_eq!(member_group_membership(&member, member.pid).unwrap(), None);
        assert_eq!(children(&member).unwrap(), [] as [super::Native; 0]);
        drop(fixture);
        assert_eq!(observe(&member).unwrap(), Observation::Gone);
    }

    #[test]
    fn a_live_process_is_described_and_an_unreaped_exited_one_is_gone() {
        let mut child = std::process::Command::new("/bin/sleep")
            .arg("0.3")
            .stdin(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let born = identity(child.id()).unwrap().unwrap();
        let described = seen(&born);
        // Not reaped: the child stays a `<defunct>` entry until `wait`.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while running(&born).unwrap() && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        let defunct = (
            running(&born),
            observe(&born),
            seen(&born),
            nix::sys::signal::kill(
                nix::unistd::Pid::from_raw(i32::try_from(born.pid).unwrap()),
                None,
            ),
        );
        child.wait().unwrap();
        let described = described.unwrap().unwrap();
        assert_eq!(described.parent, std::process::id());
        assert_eq!(described.command, "sleep");
        // Recovery and inspection treat a defunct child as exited, so nobody
        // waits on it individually; it disappears when its parent reaps it.
        assert_eq!(defunct.3, Ok(()), "the child was still unreaped");
        assert!(!defunct.0.unwrap());
        assert_eq!(defunct.1.unwrap(), Observation::Gone);
        assert_eq!(defunct.2.unwrap(), None);
    }

    #[test]
    fn unverified_children_are_listed_by_parent_pid_alone() {
        let own = identity(std::process::id()).unwrap().unwrap();
        let mut child = std::process::Command::new("/bin/sleep")
            .arg("30")
            .spawn()
            .unwrap();
        let born = identity(child.id()).unwrap().unwrap();
        let listed = unverified_children(&own);
        child.kill().unwrap();
        child.wait().unwrap();
        assert!(listed.unwrap().contains(&born));
    }

    #[test]
    fn ancestry_keeps_verified_processes_when_a_higher_ancestor_cannot_be_read() {
        let me = identity(std::process::id()).unwrap().unwrap();
        let walked = ancestry(&me);
        // Under a Terminal session the root-owned login stops the walk; the
        // test process and its nearer ancestors must still be verified.
        assert_eq!(walked.processes.first(), Some(&me), "{:?}", walked.stopped);
        let parent = identity(std::os::unix::process::parent_id())
            .unwrap()
            .unwrap();
        assert_eq!(
            walked.processes.get(1),
            Some(&parent),
            "{:?}",
            walked.stopped
        );
        for (index, process) in walked.processes.iter().enumerate() {
            assert!(
                !walked.processes[..index].contains(process),
                "an ancestor repeats: {process:?}"
            );
        }
    }
}
