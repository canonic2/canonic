//! Versioned guard authority. The guard remains the child and stream owner.
use super::{
    model::{Native, Run},
    native,
};
use crate::workspaces::{
    model::{Error, Identity, Result, id},
    storage,
};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
#[cfg(unix)]
use std::time::{Duration, Instant};

// Each direction accommodates the 4,096-route inventory and endpoint guard
// map, including host names, native births and the authenticated envelope.
const REQUEST_LIMIT: usize = 4 * 1024 * 1024;
const REPLY_LIMIT: usize = 4 * 1024 * 1024;

/// The per-phase handover limit for preparation and activation, including a
/// guard's prepared successor window and the remaining activation time it can
/// accept when fenced.
#[cfg(unix)]
pub(crate) const HANDOVER_BUDGET: Duration = Duration::from_secs(35);

/// Fixtures that wait out a lost successor can shorten the budget. Managers,
/// candidates and guards inherit the override, which is active only in debug
/// builds running under `HUB_TEST_USER_DIR`.
#[cfg(unix)]
pub(crate) fn handover_budget() -> Duration {
    if cfg!(debug_assertions)
        && std::env::var_os("HUB_TEST_USER_DIR").is_some()
        && let Ok(value) = std::env::var("HUB_TEST_HANDOVER_BUDGET_MS")
        && let Ok(milliseconds) = value.parse()
        && let budget = Duration::from_millis(milliseconds)
        && (Duration::from_secs(1)..=HANDOVER_BUDGET).contains(&budget)
    {
        return budget;
    }
    HANDOVER_BUDGET
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Owner {
    pub(crate) manager: String,
    pub(crate) process: Native,
    pub(crate) token: String,
}
impl Owner {
    pub(crate) fn new(manager: String) -> Result<Self> {
        Ok(Self {
            manager,
            process: native::identity(std::process::id())?
                .ok_or_else(|| Error::new("process_identity", "controller birth is unavailable"))?,
            token: id()?,
        })
    }
}
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Receipt {
    pub(crate) version: u32,
    pub(crate) socket: PathBuf,
    pub(crate) generation: String,
    pub(crate) target: String,
    pub(crate) owner: Owner,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum Action {
    Status,
    Stop,
    Prepare { attempt: String, successor: Owner },
    Abort { attempt: String },
    Fence { attempt: String, remaining_ms: u32 },
    Adopt { attempt: String },
    Gateway { command: serde_json::Value },
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    version: u32,
    generation: String,
    target: String,
    root: Identity,
    owner: Owner,
    command: Action,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Reply {
    pub(crate) accepted: bool,
    pub(crate) guard: Native,
    pub(crate) generation: String,
    pub(crate) manager: String,
    #[serde(default)]
    pub(crate) elapsed_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) resource: Option<Result<serde_json::Value>>,
}

#[cfg(unix)]
fn encode_reply(mut reply: Reply) -> Result<Vec<u8>> {
    use canonic_supervisor_kit::frame;
    if let Ok(bytes) = frame::encode_json(&reply, REPLY_LIMIT) {
        Ok(bytes)
    } else {
        // Report capacity/encoding failure without dropping a live resource
        // owner or leaving the caller to infer it from an unexplained EOF.
        reply.resource = Some(Err(Error::new(
            "guard_protocol",
            "guard reply exceeds its encoding budget",
        )));
        frame::encode_json(&reply, REPLY_LIMIT)
            .map_err(|_| Error::new("guard_protocol", "guard reply cannot be encoded"))
    }
}

fn path(run: &Run, target: &str) -> PathBuf {
    run.plan_path
        .parent()
        .expect("generation parent")
        .join(target)
        .join("controller.json")
}

pub(crate) fn gateway_path(root: &Path) -> Result<PathBuf> {
    Ok(crate::workspaces::manager::admission::endpoint_root(root)?
        .path()
        .join("gateway.json"))
}

pub(crate) fn gateway(root: &Path) -> Result<Receipt> {
    let receipt: Receipt = storage::decode(&storage::read(&gateway_path(root)?)?)?;
    if receipt.version != 1
        || receipt.target != "gateway"
        || !crate::workspaces::model::valid_id(&receipt.generation)
    {
        return Err(Error::new("guard_protocol", "invalid gateway controller"));
    }
    Ok(receipt)
}
#[cfg(unix)]
pub(crate) fn create(
    root: &Path,
    run: &Run,
    target: &str,
    manager: &str,
) -> Result<(Receipt, SocketDirectory)> {
    use std::os::unix::fs::DirBuilderExt;

    let endpoint = crate::workspaces::manager::admission::endpoint_root(root)?;
    let owner = Owner::new(manager.into())?;
    let directory = endpoint.path().join(format!("g{}", &id()?[..6]));
    // Reserve this directory exclusively before the guard can bind. The short
    // name keeps the full socket path within the Unix IPC limit.
    std::fs::DirBuilder::new().mode(0o700).create(&directory)?;
    let reservation = SocketDirectory::open(&directory)?;
    let receipt = Receipt {
        version: 1,
        socket: directory.join(SocketDirectory::SOCKET),
        generation: run.id.clone(),
        target: target.into(),
        owner,
    };
    if let Err(error) =
        storage::encode(&receipt).and_then(|bytes| storage::atomic(&path(run, target), &bytes))
    {
        reservation.cleanup()?;
        return Err(error);
    }
    Ok((receipt, reservation))
}

/// Native ownership of the private directory reserved for one launch attempt.
/// Keeping it open also prevents its inode from being reused during cleanup.
#[cfg(unix)]
pub(crate) struct SocketDirectory {
    path: PathBuf,
    directory: std::fs::File,
}

#[cfg(unix)]
impl SocketDirectory {
    const SOCKET: &str = "s";

    fn open(path: &Path) -> Result<Self> {
        storage::private_directory(path)?;
        Ok(Self {
            path: path.into(),
            directory: std::fs::File::open(path)?,
        })
    }

    fn for_guard(root: &Path, socket: &Path) -> Result<Option<Self>> {
        let Some(parent) = socket.parent() else {
            return Ok(None);
        };
        if socket.file_name().is_some_and(|name| name == Self::SOCKET)
            && parent
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| {
                    name.strip_prefix('g').is_some_and(|suffix| {
                        suffix.len() == 6 && suffix.bytes().all(|byte| byte.is_ascii_hexdigit())
                    })
                })
        {
            let endpoints = crate::workspaces::project::endpoints(root)?.canonicalize()?;
            if parent.parent() != Some(endpoints.as_path()) {
                return Err(Error::new(
                    "guard_protocol",
                    "guard socket is outside its endpoint root",
                ));
            }
            return Self::open(parent).map(Some);
        }
        Ok(None)
    }

    fn current(&self) -> Result<bool> {
        use std::{io::ErrorKind, os::unix::fs::MetadataExt};

        let found = match std::fs::symlink_metadata(&self.path) {
            Ok(found) => found,
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(false),
            Err(error) => return Err(error.into()),
        };
        let owned = self.directory.metadata()?;
        if !found.is_dir() || (found.dev(), found.ino()) != (owned.dev(), owned.ino()) {
            return Err(Error::new(
                "guard_protocol",
                "guard socket directory was replaced",
            ));
        }
        Ok(true)
    }

    /// After the owned child is reaped, only its reserved socket can remain.
    /// Refuse unexpected entries and keep the controller receipt on failure.
    pub(crate) fn cleanup(&self) -> Result<()> {
        use std::{io::ErrorKind, os::unix::fs::FileTypeExt};

        if self.current()? {
            let socket = self.path.join(Self::SOCKET);
            match std::fs::symlink_metadata(&socket) {
                Ok(metadata) if metadata.file_type().is_socket() => std::fs::remove_file(socket)?,
                Ok(_) => {
                    return Err(Error::new(
                        "guard_protocol",
                        "guard endpoint is not a socket",
                    ));
                }
                Err(error) if error.kind() == ErrorKind::NotFound => {}
                Err(error) => return Err(error.into()),
            }
            self.remove_empty()?;
        }
        Ok(())
    }

    fn remove_empty(&self) -> Result<()> {
        if self.current()? {
            std::fs::remove_dir(&self.path)?;
        }
        Ok(())
    }
}
pub(crate) fn load(run: &Run, target: &str) -> Result<Receipt> {
    let receipt: Receipt = storage::decode(&storage::read(&path(run, target))?)?;
    if receipt.version != 1 || receipt.generation != run.id || receipt.target != target {
        return Err(Error::new(
            "guard_protocol",
            "controller receipt differs from generation",
        ));
    }
    Ok(receipt)
}

/// A completed guard needs no live clock or stop authority. Verify its final
/// generation receipt under the frozen storage binding, never a PID alone.
pub(crate) fn completed(run: &Run, target: &str, guard: &Native) -> Result<bool> {
    if native::observe(guard)? != native::Observation::Gone {
        return Ok(false);
    }
    super::plan::verify_storage(&run.plan_path)?;
    let report: super::model::Report = storage::decode(&storage::read(
        &run.plan_path
            .parent()
            .expect("generation parent")
            .join(target)
            .join("report.json"),
    )?)?;
    Ok(report.guard == *guard
        && report.generation_id == run.id
        && report.service == target
        && report.cleaned
        && (report.exit_code.is_some() || report.signal.is_some()))
}

/// Called only after the committed successor owns the writer locks. A guard
/// that finished between fencing and adoption has no live authority to rotate.
pub(crate) fn adopt_completed(
    run: &Run,
    target: &str,
    guard: &Native,
    owner: &Owner,
) -> Result<bool> {
    if !completed(run, target, guard)? {
        return Ok(false);
    }
    let mut receipt = load(run, target)?;
    receipt.owner = owner.clone();
    storage::atomic(&path(run, target), &storage::encode(&receipt)?)?;
    Ok(true)
}

#[cfg(unix)]
pub(crate) fn call(
    root: &Path,
    receipt: &Receipt,
    owner: &Owner,
    command: Action,
) -> Result<Reply> {
    call_until(
        root,
        receipt,
        owner,
        command,
        Instant::now() + Duration::from_secs(3),
    )
}
#[cfg(unix)]
pub(crate) fn call_until(
    root: &Path,
    receipt: &Receipt,
    owner: &Owner,
    command: Action,
    until: Instant,
) -> Result<Reply> {
    use canonic_supervisor_kit::{endpoint, frame};
    let until = until.min(Instant::now() + Duration::from_secs(3));
    let remaining = until
        .checked_duration_since(Instant::now())
        .filter(|r| !r.is_zero())
        .ok_or_else(|| Error::new("handover_timeout", "guard exchange budget expired"))?
        .min(Duration::from_secs(3));
    let stream = endpoint::connect_local(&receipt.socket, remaining)
        .map_err(|_| Error::new("guard_protocol", "private guard connection failed"))?;
    stream.set_read_timeout(Some(remaining))?;
    stream.set_write_timeout(Some(remaining))?;
    endpoint::check_peer(&stream)
        .map_err(|_| Error::new("peer_identity", "guard peer is not this user"))?;
    let mut wire = Wire::new(&stream, until);
    frame::write_json(
        &mut wire,
        &Request {
            version: 1,
            generation: receipt.generation.clone(),
            target: receipt.target.clone(),
            root: storage::identity(root)?,
            owner: owner.clone(),
            command,
        },
        REQUEST_LIMIT,
    )
    .map_err(|_| Error::new("guard_protocol", "guard request failed"))?;
    let reply: Reply = frame::read_json(&mut wire, REPLY_LIMIT)
        .map_err(|error| Error::new("guard_protocol", format!("guard reply failed: {error}")))?;
    if reply.generation != receipt.generation {
        return Err(Error::new("guard_protocol", "guard generation differs"));
    }
    Ok(reply)
}

#[cfg(unix)]
pub(crate) use canonic_supervisor_kit::frame::Deadline as Wire;

pub(crate) mod recovery;
#[cfg(unix)]
pub(crate) mod server;
