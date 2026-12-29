//! Explicit transfer of a Hub daemon after it has acquired its independent lease.

use super::{
    model::{Native, Report},
    native,
};
use crate::workspaces::{
    model::{Error, Result},
    storage,
};
use canonic_supervisor_kit::endpoint::{Lease, Root};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    io::{Read, Write},
    os::unix::net::{UnixListener, UnixStream},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

pub(crate) const VARIABLE: &str = "_HUB_SESSION_OWNER";
const HANDOFF_TIMEOUT: Duration = Duration::from_secs(3);
static INDEPENDENT: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

#[cfg(test)]
mod tests;

/// The session owner this process was started under. An empty value names none.
pub(crate) fn inherited() -> Option<std::ffi::OsString> {
    (!INDEPENDENT.load(std::sync::atomic::Ordering::SeqCst))
        .then(|| std::env::var_os(VARIABLE))
        .flatten()
        .filter(|owner| !owner.is_empty())
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Transfer {
    pub(crate) process: Native,
    pub(crate) owner: String,
    pub(crate) endpoint: PathBuf,
}

/// Called only after taking `lease`, before starting any independent resources.
pub(crate) fn acquired(_lease: &Lease, root: &Root, owner: &str) -> Result<()> {
    let Some(path) = inherited() else {
        INDEPENDENT.store(true, std::sync::atomic::Ordering::SeqCst);
        return Ok(());
    };
    #[cfg(debug_assertions)]
    if let Some(root) = std::env::var_os("HUB_TEST_USER_DIR")
        && std::fs::remove_file(Path::new(&root).join("hold-session-handoff")).is_ok()
    {
        // Give the original guard time to observe the detached birth.
        std::thread::sleep(Duration::from_millis(200));
    }
    let mut stream = UnixStream::connect(path).map_err(|error| {
        Error::new(
            "ownership_transfer",
            format!("session owner is unavailable: {error}"),
        )
    })?;
    stream.set_read_timeout(Some(HANDOFF_TIMEOUT))?;
    stream.set_write_timeout(Some(HANDOFF_TIMEOUT))?;
    let transfer = Transfer {
        process: native::identity(std::process::id())?
            .ok_or_else(|| Error::new("process_identity", "daemon birth is unavailable"))?,
        owner: owner.into(),
        endpoint: root.path().into(),
    };
    stream.write_all(&storage::encode(&transfer)?)?;
    stream.shutdown(std::net::Shutdown::Write)?;
    let mut ack = [0];
    stream.read_exact(&mut ack)?;
    if ack == [3] {
        return Err(Error::new(
            "ownership_capacity",
            "session owner reached its 128 retained daemon handoffs; end the old session before starting another manager",
        ));
    }
    if ack != [1] {
        return Err(Error::new(
            "ownership_transfer",
            if ack == [2] {
                "session owner refused the daemon transfer during cleanup"
            } else {
                "session owner could not verify the daemon's ownership transfer"
            },
        ));
    }
    INDEPENDENT.store(true, std::sync::atomic::Ordering::SeqCst);
    Ok(())
}

pub(super) struct Transfers {
    listener: UnixListener,
    path: PathBuf,
    identity: crate::workspaces::model::Identity,
    membership: std::cell::RefCell<Membership>,
    pending: BTreeMap<u32, (Native, Instant)>,
    /// How long the guard loop waits for one client.
    client_timeout: Duration,
}

pub(super) fn guard(
    root: &Path,
    _generation: &str,
    _service: &str,
    mut command: super::model::Command,
) -> Result<(super::model::Command, Transfers)> {
    let directory = crate::workspaces::project::endpoints(root)?.join("o");
    storage::directory(&directory)?;
    stale_sockets(&directory)?;
    let owner = native::identity(std::process::id())?
        .ok_or_else(|| Error::new("process_identity", "guard birth is unavailable"))?;
    let path = directory.join(format!(
        "{}-{:x}-{:x}.sock",
        owner.pid, owner.birth_seconds, owner.birth_micros
    ));
    crate::workspaces::project::check_socket(&path)?;
    let transfers = Transfers::open(&path)?;
    command
        .environment
        .insert(VARIABLE.into(), path.to_string_lossy().into_owned());
    Ok((command, transfers))
}

pub(crate) fn transferred(report: &Report, process: &Native) -> bool {
    Transfers::contains(report, process)
}

impl Transfers {
    pub(super) fn open(path: &Path) -> Result<Self> {
        use std::os::unix::fs::PermissionsExt;
        let listener = UnixListener::bind(path)?;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
        listener.set_nonblocking(true)?;
        let identity = storage::entry_identity(path)?.0;
        Ok(Self {
            listener,
            path: path.into(),
            identity,
            membership: std::cell::RefCell::new(Membership::default()),
            pending: BTreeMap::new(),
            client_timeout: Duration::from_millis(100),
        })
    }

    pub(super) fn retain_pending(&mut self, known: &BTreeMap<u32, Native>) {
        self.pending
            .retain(|pid, (birth, _)| known.get(pid) == Some(birth));
    }

    /// A launched Hub daemon changes groups before it can acquire a lease
    /// and request transfer. Keep its exact birth in the session inventory
    /// during the bounded exchange.
    pub(super) fn awaiting_handoff(&mut self, process: &Native) -> bool {
        let now = Instant::now();
        if let Some((birth, until)) = self.pending.get(&process.pid)
            && birth == process
        {
            return now < *until;
        }
        if !same_hub_image(process.pid) || !native::matches(process).unwrap_or(false) {
            return false;
        }
        self.pending
            .insert(process.pid, (process.clone(), now + HANDOFF_TIMEOUT));
        true
    }

    /// Admission is serialized with stop and receipt publication by the guard loop.
    pub(super) fn poll(
        &self,
        report: &mut Report,
        closing: bool,
        publish: impl Fn(&Report) -> Result<()>,
    ) -> Result<()> {
        for _ in 0..8 {
            let (mut stream, _) = match self.listener.accept() {
                Ok(client) => client,
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => break,
                Err(_) => break,
            };
            if stream
                .set_nonblocking(false)
                .and_then(|()| stream.set_read_timeout(Some(self.client_timeout)))
                .and_then(|()| stream.set_write_timeout(Some(self.client_timeout)))
                .is_err()
            {
                continue;
            }
            let accepted = if closing {
                // Closing the stream on a client that is still sending would
                // fail its write, and it would never read the refusal.
                self.request(&stream).map(|_| false)
            } else {
                self.accept(&stream, report)
            };
            let response = match accepted {
                Ok(true) => {
                    publish(report)?;
                    1
                }
                Err(error) if error.code == "ownership_capacity" => 3,
                _ => 0,
            };
            let _ = stream.write_all(&[if closing { 2 } else { response }]);
        }
        Ok(())
    }

    /// What the client sends until it stops writing, reaches 16 KiB or runs out
    /// of time, so a slow client cannot hold up the guard loop.
    fn request(&self, mut stream: &UnixStream) -> Result<Vec<u8>> {
        let deadline = Instant::now() + self.client_timeout;
        let mut bytes = Vec::new();
        let mut chunk = [0; 4096];
        while bytes.len() < 16 * 1024 && Instant::now() < deadline {
            match stream.read(&mut chunk) {
                Ok(0) => break,
                Ok(read) => bytes.extend_from_slice(&chunk[..read]),
                Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
                Err(error) => return Err(error.into()),
            }
        }
        Ok(bytes)
    }

    fn accept(&self, stream: &UnixStream, report: &mut Report) -> Result<bool> {
        use nix::sys::socket::{getsockopt, sockopt::LocalPeerPid};
        let pid = u32::try_from(
            getsockopt(stream, LocalPeerPid)
                .map_err(|_| Error::new("peer_identity", "transfer peer is unavailable"))?,
        )
        .map_err(|_| Error::new("peer_identity", "invalid transfer peer"))?;
        let transfer: Transfer = storage::decode(&self.request(stream)?)?;
        let peer = native::identity(pid)?;
        let root = Root::explicit(&transfer.endpoint)
            .map_err(|_| Error::new("ownership_transfer", "invalid independent owner endpoint"))?;
        let lineage = native::ancestry(&transfer.process);
        if peer.as_ref() != Some(&transfer.process)
            || !same_hub_image(pid)
            || !root.leased().unwrap_or(false)
            || !matches!(transfer.owner.as_str(), "project_manager" | "user_manager")
            || native::group_membership(&transfer.process, report.guard.pid)? != Some(false)
            || !lineage.processes.iter().any(|ancestor| {
                report.application.as_ref() == Some(ancestor) || report.members.contains(ancestor)
            })
        {
            return Ok(false);
        }
        if report.transferred.len() >= 128 {
            return Err(Error::new(
                "ownership_capacity",
                "session handoff inventory is full",
            ));
        }
        report.members.retain(|member| member != &transfer.process);
        report
            .escaped_members
            .retain(|member| member != &transfer.process);
        if report.escaped_members.is_empty() {
            report.issues.retain(|issue| issue != "process_escaped");
            report.escaped = None;
        }
        report.transferred.push(transfer);
        Ok(true)
    }

    pub(super) fn contains(report: &Report, process: &Native) -> bool {
        if report.transferred.is_empty() {
            return false;
        }
        if report
            .transferred
            .iter()
            .any(|transfer| transfer.process == *process)
        {
            return true;
        }
        let ancestry = native::ancestry(process);
        report
            .transferred
            .iter()
            .any(|transfer| ancestry.processes.contains(&transfer.process))
    }

    pub(super) fn excludes(&self, report: &Report, process: &Native) -> bool {
        self.membership.borrow_mut().contains(
            &report.transferred,
            &report.guard,
            process,
            native::ancestry,
        )
    }
}

fn same_hub_image(pid: u32) -> bool {
    i32::try_from(pid)
        .ok()
        .and_then(|pid| libproc::proc_pid::pidpath(pid).ok())
        .is_some_and(|path| {
            std::env::current_exe().is_ok_and(|current| same_program(Path::new(&path), &current))
        })
}

fn same_program(peer: &Path, current: &Path) -> bool {
    match (peer.canonicalize(), current.canonicalize()) {
        (Ok(peer), Ok(current)) => peer == current,
        _ => false,
    }
}

/// Process births, not PIDs, identify cached membership. New handoffs invalidate
/// earlier negative results; uncertain ancestry is never cached as absence.
#[derive(Default)]
struct Membership {
    transfers: usize,
    entries: std::collections::BTreeMap<u32, (Native, bool)>,
}

impl Membership {
    fn contains(
        &mut self,
        transfers: &[Transfer],
        guard: &Native,
        process: &Native,
        observe: impl FnOnce(&Native) -> native::Ancestry,
    ) -> bool {
        if transfers.is_empty() {
            return false;
        }
        if self.transfers != transfers.len() {
            self.entries.clear();
            self.transfers = transfers.len();
        }
        if let Some((birth, result)) = self.entries.get(&process.pid)
            && birth == process
        {
            return *result;
        }
        let direct = transfers
            .iter()
            .any(|transfer| transfer.process == *process);
        let ancestry = (!direct).then(|| observe(process));
        let found = direct
            || ancestry.as_ref().is_some_and(|ancestry| {
                transfers
                    .iter()
                    .any(|transfer| ancestry.processes.contains(&transfer.process))
            });
        let verified = found
            || ancestry.as_ref().is_some_and(|ancestry| {
                ancestry.stopped.is_none() || ancestry.processes.contains(guard)
            });
        if verified {
            if self.entries.len() >= 4096 {
                self.entries.clear();
            }
            self.entries.insert(process.pid, (process.clone(), found));
        }
        found
    }
}

/// A socket name records its guard's native birth, so a later guard can remove
/// abandoned entries after SIGKILL without probing or unlinking a live listener.
fn stale_sockets(directory: &Path) -> Result<()> {
    use std::os::unix::fs::FileTypeExt;
    for entry in std::fs::read_dir(directory)? {
        let path = entry?.path();
        let Some(name) = path.file_stem().and_then(|name| name.to_str()) else {
            continue;
        };
        let fields: Vec<_> = name.split('-').collect();
        if path.extension().is_none_or(|extension| extension != "sock") || fields.len() != 3 {
            continue;
        }
        let (Ok(pid), Ok(birth_seconds), Ok(birth_micros)) = (
            fields[0].parse(),
            u64::from_str_radix(fields[1], 16),
            u64::from_str_radix(fields[2], 16),
        ) else {
            continue;
        };
        let Ok(metadata) = std::fs::symlink_metadata(&path) else {
            continue;
        };
        if !metadata.file_type().is_socket() {
            continue;
        }
        let Ok((identity, _)) = storage::entry_identity(&path) else {
            continue;
        };
        if native::matches(&Native {
            pid,
            birth_seconds,
            birth_micros,
        })
        .is_ok_and(|alive| !alive)
            && storage::entry_identity(&path).is_ok_and(|(current, _)| current.matches(&identity))
        {
            match std::fs::remove_file(&path) {
                Ok(()) => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => return Err(error.into()),
            }
        }
    }
    Ok(())
}

impl Drop for Transfers {
    fn drop(&mut self) {
        if storage::entry_identity(&self.path)
            .is_ok_and(|(identity, _)| identity.matches(&self.identity))
        {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}
