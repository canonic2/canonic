//! Private filesystem boundaries, a single-writer lease and checksummed durable state.

use self::STATE_VERSION as VERSION;
use super::manager::admission::{Pin, Pins};
use super::model::{Binding, Error, Identity, MAX_STATE, Registry, Result, id};
use canonic_supervisor_kit::endpoint::Lease;
use serde::{Deserialize, Serialize};
use std::sync::Arc;
pub(crate) mod assessment;
mod journal;
mod portability;
mod records_dir;
pub(crate) use assessment::{pinned_bodies, receipt};
pub(crate) use portability::{freeze, join as join_relative, portable, thaw};
#[cfg(unix)]
mod stamp;
#[cfg(unix)]
pub(crate) use stamp::{Stamp, of as stamp};
mod update;
pub(crate) use update::stamp_touched;
mod writer;
pub(crate) use writer::Pending;
pub(crate) mod history;
mod upgrades;
pub(crate) const STATE_VERSION: u32 = 25;
#[cfg(unix)]
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::{
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    path::{Path, PathBuf},
};

/// The project state's private record of the last background manager start's output.
pub(super) const STARTUP_LOG: &str = "manager-start.log";

pub(crate) use canonic_hub_foundation::filesystem::{
    binding, entry_identity, identity, matches_identity, verify,
};

/// Flushes a file through the filesystem to the drive before a later rename or
/// commit depends on it. Every durable write in Hub goes through this function;
/// [`sync_directory`] flushes a directory. On macOS this is `fsync`, not
/// the `F_FULLFSYNC` that `File::sync_all` issues: that also empties the
/// drive's write cache and waits behind every other process's flush.
pub(crate) fn sync(file: &File) -> std::io::Result<()> {
    #[cfg(target_os = "macos")]
    {
        nix::unistd::fsync(file).map_err(std::io::Error::from)
    }
    #[cfg(not(target_os = "macos"))]
    {
        file.sync_all()
    }
}

/// Makes the entries of the directory at `path` durable after one was created,
/// renamed or removed. Windows refuses to open a directory as a file and has no
/// equivalent flush, so there this does nothing.
#[cfg_attr(
    not(unix),
    expect(clippy::unnecessary_wraps, reason = "only Unix syncs the directory")
)]
pub(crate) fn sync_directory(path: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    sync(&File::open(path)?)?;
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}

pub(crate) fn directory(path: &Path) -> Result<()> {
    let builder = fs::DirBuilder::new();
    #[cfg(unix)]
    let builder = {
        let mut builder = builder;
        builder.mode(0o700);
        builder
    };
    match builder.create(path) {
        Ok(()) => {
            sync_directory(
                path.parent()
                    .ok_or_else(|| Error::new("data_root", "directory has no parent"))?,
            )?;
        }
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(error) => return Err(Error::io("create", path, &error)),
    }
    // Refuses a macOS volume without a persistent ID. Windows has no native
    // directory identity to read.
    #[cfg(unix)]
    identity(path)?;
    private_directory(path)?;
    sync_directory(path)?;
    Ok(())
}

#[cfg(unix)]
pub(crate) fn prepare(path: &Path) -> Result<PathBuf> {
    // Project state sits in the project's private, Git-ignored `.hub/local/`.
    if path.ends_with(super::project::STATE)
        && let Some(project) = path.ancestors().nth(3)
    {
        crate::integrations::mcp_project::prepare_local(project)
            .map_err(|error| Error::new("project_state", error.to_string()))?;
    }
    if !path.exists() {
        let parent = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        fs::create_dir_all(parent)?;
        directory(path)?;
    }
    // The selected root itself must not be an alias. Parent aliases (such as
    // macOS /tmp) resolve before any owned children are addressed.
    directory(path)?;
    Ok(path.canonicalize()?)
}

pub(crate) fn regular(path: &Path) -> Result<()> {
    regular_metadata(&inspect(path)?)
}

/// A state entry's own metadata; a failure names the entry.
fn inspect(path: &Path) -> Result<fs::Metadata> {
    fs::symlink_metadata(path).map_err(|cause| Error::io("inspect", path, &cause))
}

fn regular_metadata(metadata: &fs::Metadata) -> Result<()> {
    if !metadata.is_file() || metadata.file_type().is_symlink() {
        return Err(Error::new(
            "state_file",
            "expected a private regular state file",
        ));
    }
    #[cfg(unix)]
    if metadata.permissions().mode() & 0o077 != 0 {
        return Err(Error::new(
            "private_permissions",
            "Hub-owned files must have mode 0600",
        ));
    }
    Ok(())
}

pub(crate) fn read(path: &Path) -> Result<Vec<u8>> {
    regular(path)?;
    read_bounded(File::open(path).map_err(|cause| Error::io("read", path, &cause))?)
}

fn read_bounded(file: File) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    file.take((MAX_STATE + 1) as u64).read_to_end(&mut bytes)?;
    if bytes.len() > MAX_STATE {
        return Err(Error::new("state_limit", "state input exceeds 64 MiB"));
    }
    Ok(bytes)
}

pub(crate) fn options() -> OpenOptions {
    let options = OpenOptions::new();
    #[cfg(unix)]
    let options = {
        let mut options = options;
        options.mode(0o600);
        options
    };
    options
}

pub(crate) fn atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    let next = path.with_extension(format!("{}.pending", id()?));
    let mut file = options()
        .write(true)
        .create_new(true)
        .open(&next)
        .map_err(|cause| Error::io("create", &next, &cause))?;
    file.write_all(bytes)?;
    sync(&file)?;
    drop(file);
    match fs::symlink_metadata(path) {
        Ok(_) => regular(path)?,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    fs::rename(&next, path)?;
    sync_directory(
        path.parent()
            .ok_or_else(|| Error::new("state_path", "missing parent"))?,
    )?;
    Ok(())
}

pub(crate) fn decode<T: serde::de::DeserializeOwned>(bytes: &[u8]) -> Result<T> {
    serde_json::from_slice(bytes).map_err(|_| {
        Error::new(
            "corrupt_state",
            "invalid or unsupported private record; preserve files for inspection",
        )
    })
}

pub(crate) fn encode<T: Serialize>(value: &T) -> Result<Vec<u8>> {
    serde_json::to_vec(value).map_err(|_| Error::new("state_encoding", "record cannot be encoded"))
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Format {
    version: u32,
    root_id: String,
    /// The state folder's native identity in formats 8 and 9; conversion to
    /// format 10 drops it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    identity: Option<Identity>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    files: Option<Files>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    repair_id: Option<String>,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Files {
    registry: String,
    journal: String,
}

impl Format {
    /// The registry and journal file names: unnamed for format 2, otherwise
    /// named by the format's own version.
    fn files(&self) -> Result<(&str, &str)> {
        match &self.files {
            None => Ok(("registry.json", "journal.jsonl")),
            Some(files)
                if files.registry == registry_name(self.version)
                    && files.journal == journal_name(self.version) =>
            {
                Ok((&files.registry, &files.journal))
            }
            Some(files)
                if (8..=VERSION).contains(&self.version)
                    && self.repair_id.as_ref().is_some_and(|id| {
                        super::model::valid_id(id)
                            && files.registry == format!("state-sets/{id}/registry.json")
                            && files.journal == format!("state-sets/{id}/journal.jsonl")
                    }) =>
            {
                Ok((&files.registry, &files.journal))
            }
            _ => Err(Error::new("state_files", "unsupported state file binding")),
        }
    }
}

fn format_at(root: &Path) -> Result<Format> {
    upgrades::format(root, &read(&root.join("format.json"))?)
}

/// Read the source codec for a manager transfer without opening a writer.
#[cfg(unix)]
pub(crate) fn handover_source(root: &Path) -> Result<u32> {
    let source = format_at(root)?.version;
    // Live adoption is qualified separately from the historical disk readers.
    // The candidate checks whether live clients or guards still depend on the
    // source format before converting a preserved handover record.
    if (17..=VERSION).contains(&source) {
        Ok(source)
    } else {
        Err(Error::new(
            "handover_deferred",
            "this Hub release cannot adopt live work from the saved state format; let the old manager retire and retry",
        ))
    }
}

/// The private file holding the current writer's random capability.
const CAPABILITY: &str = "manager.capability";

/// Expected owner from the small format header and the capability the current
/// writer wrote, without registry replay. A state no writer of this build has
/// opened requires a capability no manager holds.
#[cfg(unix)]
pub(crate) fn manager_binding(root: &Path) -> Result<Option<super::model::StateBinding>> {
    if !root.join("format.json").try_exists()? {
        return Ok(None);
    }
    let format = format_at(root)?;
    Ok(Some(super::model::StateBinding {
        root_id: format.root_id,
        capability: read_capability(root)?,
    }))
}

fn read_capability(root: &Path) -> Result<String> {
    let path = root.join(CAPABILITY);
    if !path.try_exists()? {
        return Ok("hub-state-unclaimed".into());
    }
    String::from_utf8(read(&path)?)
        .ok()
        .filter(|text| {
            text.strip_prefix("hub-state-")
                .is_some_and(super::model::valid_id)
        })
        .ok_or_else(|| Error::new("corrupt_state", "invalid manager capability"))
}

/// A new capability for the writer that now owns `root`, so a client never
/// reaches a manager that opened this state before or another state.
#[cfg(unix)]
fn claim_capability(root: &Path) -> Result<String> {
    let _traced = crate::interface::trace::span("manager.capability");
    let capability = format!("hub-state-{}", id()?);
    atomic(&root.join(CAPABILITY), capability.as_bytes())?;
    Ok(capability)
}

/// Validates each ancestor of a marker-selected private metadata file.
fn state_path(root: &Path, relative: &str) -> Result<PathBuf> {
    let path = Path::new(relative);
    if path.is_absolute()
        || path
            .components()
            .any(|c| !matches!(c, std::path::Component::Normal(_)))
    {
        return Err(Error::new("state_files", "unsafe metadata path"));
    }
    let mut current = root.to_path_buf();
    if let Some(parent) = path.parent() {
        for part in parent.components() {
            current.push(part);
            private_directory(&current)?;
        }
    }
    Ok(root.join(path))
}

pub(crate) fn private_directory(path: &Path) -> Result<()> {
    let metadata = inspect(path)?;
    if !metadata.is_dir() || metadata.file_type().is_symlink() {
        return Err(Error::new(
            "path_identity",
            "expected a directory, not a symlink",
        ));
    }
    #[cfg(unix)]
    if metadata.permissions().mode() & 0o077 != 0 {
        return Err(Error::new(
            "private_permissions",
            "Hub-owned directories must have mode 0700",
        ));
    }
    Ok(())
}

/// The registry snapshot file of state `version` from format 3 on.
fn registry_name(version: u32) -> String {
    format!("registry.v{version}.json")
}

/// The journal file of state `version` from format 3 on.
fn journal_name(version: u32) -> String {
    format!("journal.v{version}.jsonl")
}

/// The project state's root ID from its format receipt, read without the writer lease.
pub(crate) fn root_id(path: &Path) -> Result<String> {
    let format = format_at(path)?;
    Ok(format.root_id)
}

/// Ensures project state at `path` has a readable format receipt and returns
/// its `root_id`, for cross-platform link tests.
#[cfg(test)]
pub(crate) fn test_root_id(path: &Path) -> Result<String> {
    #[cfg(unix)]
    {
        Ok(Store::open(path)?.root_id.clone())
    }
    #[cfg(not(unix))]
    {
        fs::create_dir_all(path)?;
        let marker = path.join("format.json");
        if !marker.exists() {
            atomic(
                &marker,
                &encode(&Format {
                    version: VERSION,
                    root_id: id()?,
                    identity: None,
                    files: None,
                    repair_id: None,
                })?,
            )?;
        }
        root_id(path)
    }
}

pub(crate) fn root_receipt(path: &Path, root_id: &str) -> Result<Binding> {
    let format = format_at(path)?;
    if format.version != VERSION || format.root_id != root_id {
        return Err(Error::new(
            "path_replaced",
            "data root no longer matches its ownership receipt",
        ));
    }
    binding(path)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Entry {
    version: u32,
    root_id: String,
    previous: String,
    state: Registry,
    digest: String,
}

/// An [`Entry`] encoded from borrowed parts, with the same fields in the same
/// order, so the writer can save its snapshot without copying the state.
#[derive(Serialize)]
struct Saved<'a> {
    version: u32,
    root_id: &'a str,
    previous: &'a str,
    state: &'a Registry,
    digest: &'a str,
}

#[cfg(unix)]
fn digest(root: &str, previous: &str, state: &Registry) -> Result<String> {
    digest_version(VERSION, root, previous, state)
}

/// The digest of a complete registry entry: every entry before format 16,
/// and from format 16 the opening checkpoints written for a new or converted
/// state.
fn digest_version(version: u32, root: &str, previous: &str, state: &Registry) -> Result<String> {
    Ok(crate::interface::hash::digest(&encode(&(
        version, root, previous, state,
    ))?))
}

/// Refuses an append that would leave the journal without room for the
/// outcomes `state` has promised. Outcome space is reserved before effects are
/// admitted, so later aliases cannot consume capacity promised to accepted
/// operations. `journal` is the journal's length with every queued entry.
fn journal_room(journal: usize, state: &Registry, appended: usize) -> Result<()> {
    let headroom = 16384_usize
        .saturating_mul(promised_outcomes(state))
        .saturating_mul(3);
    if appended > MAX_STATE || journal.saturating_add(appended).saturating_add(headroom) > MAX_STATE
    {
        return Err(Error::new(
            "journal_limit",
            "journal capacity reached; no ownership records were evicted",
        ));
    }
    Ok(())
}

/// The outcomes `state` has promised to record: one per unfinished
/// registration whose effects are admitted and three per run that has not
/// stopped. Reads live work only. A registration still `Accepted` waits in a
/// preparation queue with no effects, so it reserves nothing: the commit that
/// begins its effects reserves its outcome, and any number may wait.
pub(crate) fn promised_outcomes(state: &Registry) -> usize {
    let registrations = state
        .operations
        .live()
        .filter(|(_, operation)| {
            operation.runtime_id.is_none()
                && !operation.phase.terminal()
                && !(operation.phase == super::model::Phase::Accepted
                    && operation.runtime_command.is_none())
        })
        .count();
    registrations + state.runs.live().count() * 3
}

/// Journal entries a failed compaction waits before the writer tries again.
pub(super) const COMPACT_AFTER: usize = 32;
/// Deltas after a checkpoint may grow to the checkpoint's own size, and at
/// least to this, before the next commit compacts. Replay then reads at most
/// about twice the registry, and each byte committed pays for a bounded share
/// of the next checkpoint, however large the registry.
pub(super) const MIN_JOURNAL_TAIL: usize = 1024 * 1024;

/// Whether a journal of `journal` bytes opening with a `checkpoint`-byte
/// checkpoint is due for compaction: once its tail outgrows the checkpoint,
/// or sooner, when a large checkpoint would otherwise let the journal limit
/// refuse commits first: once the next quarter of the limit no longer fits.
/// A tail under [`MIN_JOURNAL_TAIL`] is never due.
fn compaction_due(journal: usize, checkpoint: usize, state: &Registry) -> bool {
    let tail = journal.saturating_sub(checkpoint);
    tail > MIN_JOURNAL_TAIL
        && (tail > checkpoint || journal_room(journal, state, MAX_STATE / 4).is_err())
}

/// The journal segment compaction replaced, kept beside the journal for
/// inspection and never read: `journal.jsonl` keeps `journal.previous.jsonl`.
#[cfg(unix)]
fn previous_segment(journal: &Path) -> PathBuf {
    journal.with_extension("previous.jsonl")
}

/// How long a reader keeps retrying while commits keep changing the files.
#[cfg(unix)]
const READ_RACE_LIMIT: std::time::Duration = std::time::Duration::from_secs(2);

/// Retries of a corruption refusal while the state files stay unchanged: an
/// append still being written looks like an incomplete tail until it ends.
#[cfg(unix)]
const QUIET_RETRIES: usize = 3;

/// How long a reader waits for a first initialization, which writes the
/// format record last. No stamp shows its progress before that record exists.
#[cfg(unix)]
const INITIALIZATION_LIMIT: std::time::Duration = std::time::Duration::from_millis(500);

/// Reads state without the writer lease, retrying a corruption refusal that
/// a concurrent commit can cause. A reader takes the snapshot and then the
/// journal, so a commit that compacts in between leaves it a snapshot the
/// new journal no longer holds; the files' stamp then differs, and the read
/// is retried for as long as commits keep changing them, up to `limit`.
/// While the stamp stays the same, [`QUIET_RETRIES`] retries cover an append
/// in progress; a refusal that outlasts them is returned. State still being
/// initialized is retried up to [`INITIALIZATION_LIMIT`]. `seen` is the
/// stamp taken before the first read.
#[cfg(unix)]
fn settled<S: PartialEq>(
    mut seen: S,
    mut read: impl FnMut() -> Result<Registry>,
    mut stamp: impl FnMut() -> S,
    limit: std::time::Duration,
) -> Result<Registry> {
    let started = std::time::Instant::now();
    let mut quiet = 0;
    loop {
        let outcome = read();
        let (initializing, limit) = match &outcome {
            Err(error) if error.code == "incomplete_state" => {
                (true, limit.min(INITIALIZATION_LIMIT))
            }
            Err(error) if matches!(error.code.as_str(), "corrupt_journal" | "corrupt_state") => {
                (false, limit)
            }
            _ => return outcome,
        };
        let now = stamp();
        if now == seen && !initializing {
            quiet += 1;
        }
        if quiet > QUIET_RETRIES || started.elapsed() >= limit {
            return outcome;
        }
        seen = now;
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
}

pub(crate) struct Store {
    pub(crate) root: PathBuf,
    pub(crate) root_id: String,
    pub(crate) state: Registry,
    /// Exact portable forms of the last committed node plans, held by the writer.
    stored_node_plans: portability::NodePlans,
    /// Resolved allocations paired with the committed portable forms.
    resolved_node_plans: portability::NodePlans,
    pub(crate) poisoned: bool,
    /// Irreversible: every retained store reference refuses subsequent writes.
    pub(crate) handover_fenced: bool,
    /// The state folder as this store opened it: a runtime guard against a
    /// replacement while it is open, never persisted.
    native_identity: Identity,
    /// This writer's random manager capability; inspection reads the current one.
    capability: String,
    digest: String,
    /// The current entry's predecessor digest, which its checkpoint keeps.
    previous: String,
    /// Entries in the current journal, counting its opening checkpoint.
    entries: usize,
    /// Bytes of the current journal's opening checkpoint.
    checkpoint_bytes: usize,
    /// Bytes of the current journal, checkpoint included.
    journal_bytes: usize,
    /// The entry count from which compaction runs whatever the journal's size:
    /// at once for a [renewed](Self::renew_checkpoint) checkpoint, or
    /// [`COMPACT_AFTER`] entries after a failure. Without it, size decides.
    compact_from: Option<usize>,
    /// Workspaces whose committed entries dropped history references; their
    /// segments are rewritten once those entries are durable, so a refused or
    /// lost commit never names a bundle a rewrite erased.
    history_due: std::collections::BTreeSet<String>,
    registry_path: PathBuf,
    journal_path: PathBuf,
    /// Writer authority; inspection stores have none and cannot commit.
    lease: Option<Arc<Lease>>,
    /// Native directory lock travels with a rename; socket locations do not.
    instance_lease: Option<crate::integrations::mcp_project::EntriesLock>,
    /// The manager's hold on committed unfinished work it owns.
    owner: Option<(Arc<Pins>, String)>,
    /// A serving manager keeps retrying blocked runtime cleanup after a request ends.
    owner_mode: OwnerMode,
    /// The registry as last committed, for readers that need no lock.
    versions: Versions,
    /// Appends and flushes queued entries in commit order.
    writer: Arc<writer::Writer>,
    /// A checkpoint being written off the commit path.
    background: Option<Background>,
    /// Whether due checkpoints run off the commit path; unit tests compact in
    /// place, so their journal assertions see each compaction at once.
    background_checkpoints: bool,
}

/// A closed store leaves no checkpoint writing behind it.
impl Drop for Store {
    fn drop(&mut self) {
        self.install_checkpoint(true);
    }
}

/// The registry as of one commit, with the facts readers report beside it.
/// Copying the registry shares every record, so publishing one costs no copy.
#[derive(Debug)]
pub(crate) struct Version {
    pub(crate) state: Registry,
    pub(crate) root: PathBuf,
    pub(crate) root_id: String,
    /// A durable write failed: memory and the journal may disagree.
    pub(crate) poisoned: bool,
}

impl Version {
    /// This version's facts beside another registry.
    pub(crate) fn with_state(&self, state: Registry) -> Self {
        Self {
            state,
            root: self.root.clone(),
            root_id: self.root_id.clone(),
            poisoned: self.poisoned,
        }
    }
}

/// Where a store publishes its committed versions. Readers clone the current
/// one under a brief read lock and never wait for a commit or its flush.
#[derive(Clone, Debug)]
pub(crate) struct Versions(Arc<std::sync::RwLock<Arc<Version>>>);

impl Versions {
    fn new(version: Version) -> Self {
        Self(Arc::new(std::sync::RwLock::new(Arc::new(version))))
    }

    /// The registry as of the latest commit.
    pub(crate) fn current(&self) -> Arc<Version> {
        let current = self
            .0
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        Arc::clone(&current)
    }

    fn publish(&self, version: Version) {
        *self
            .0
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Arc::new(version);
    }

    /// Republishes the current registry marked poisoned, for a failure that
    /// left memory or the journal unlike any committed version.
    fn publish_poisoned(&self) {
        let current = self.current();
        self.publish(Version {
            poisoned: true,
            ..current.with_state(current.state.clone())
        });
    }
}

#[derive(Clone, Copy)]
#[cfg_attr(
    not(unix),
    expect(
        dead_code,
        reason = "only the Unix workspace manager serves as an owner"
    )
)]
pub(crate) enum OwnerMode {
    InProcess,
    Manager,
}

/// Unfinished operations, live generations and blocked runtime cleanup keep the
/// serving manager running.
pub(crate) fn owns_work(state: &Registry, manager: &str, mode: OwnerMode) -> bool {
    state
        .closures
        .live()
        .any(|(_, close)| close.manager_id == manager && close.active())
        || state
            .operations
            .live()
            .any(|(_, operation)| operation.manager_id == manager && !operation.phase.terminal())
        || state
            .runs
            .live()
            .any(|(_, run)| run_holds_owner(state, run, manager, mode))
}

pub(super) fn run_holds_owner(
    state: &Registry,
    run: &crate::execution::process::model::Run,
    manager: &str,
    mode: OwnerMode,
) -> bool {
    // A serving manager retries blocked cleanup from a predecessor. A
    // command's in-process owner can return once its workers finish the attempt.
    (matches!(mode, OwnerMode::Manager)
        && run.state == super::model::RuntimeState::RecoveryRequired)
        || state
            .executions
            .instances
            .get(&run.id)
            .map_or(run.manager_id == manager, |instance| {
                instance.manager_id == manager
            })
}

/// Refuses project state whose format this build cannot serve, before a
/// manager is started for it; missing state is initialized by the manager.
#[cfg(unix)]
pub(crate) fn check_format(root: &Path) -> Result<()> {
    match fs::symlink_metadata(root.join("format.json")) {
        Ok(_) => format_at(root).map(|_| ()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error.into()),
    }
}

/// The refusal for work that needs a workspace when `root` holds no state yet.
fn no_workspaces(root: &Path) -> Error {
    let command = |arguments| super::project::command(root, arguments);
    Error::new(
        "workspace_not_found",
        format!(
            "this project has no workspaces yet; create one with {}, or register an existing folder with {}, then retry",
            command("workspace create NAME"),
            command("workspace attach NAME PATH")
        ),
    )
}

/// Refuses work that needs a workspace while `root` holds no state.
pub(crate) fn require_workspaces(root: &Path) -> Result<()> {
    if root.join("format.json").try_exists()? {
        Ok(())
    } else {
        Err(no_workspaces(root))
    }
}

impl Store {
    pub(crate) fn manager_binding(&self) -> super::model::StateBinding {
        super::model::StateBinding {
            root_id: self.root_id.clone(),
            capability: self.capability.clone(),
        }
    }
    /// Frozen inspection state has no writer lease and cannot commit. Opening
    /// it never runs startup reconciliation or removes interrupted writes.
    pub(crate) fn inspection(path: &Path) -> Result<Self> {
        let state = Self::snapshot(path)?;
        require_workspaces(path)?;
        let root = path.canonicalize()?;
        let format = format_at(&root)?;
        let (registry, journal) = format.files()?;
        let versions = Versions::new(Version {
            state: state.clone(),
            root: root.clone(),
            root_id: format.root_id.clone(),
            poisoned: false,
        });
        let journal_path = state_path(&root, journal)?;
        Ok(Self {
            writer: writer::Writer::new(journal_path.clone(), versions.clone(), None),
            background: None,
            background_checkpoints: false,
            versions,
            registry_path: state_path(&root, registry)?,
            journal_path,
            native_identity: identity(&root)?,
            capability: read_capability(&root)?,
            root,
            root_id: format.root_id,
            state,
            stored_node_plans: portability::NodePlans::new(),
            resolved_node_plans: portability::NodePlans::new(),
            poisoned: false,
            handover_fenced: false,
            digest: String::new(),
            previous: String::new(),
            entries: 0,
            checkpoint_bytes: 0,
            journal_bytes: 0,
            compact_from: None,
            history_due: std::collections::BTreeSet::new(),
            lease: None,
            instance_lease: None,
            owner: None,
            owner_mode: OwnerMode::InProcess,
        })
    }

    /// Read committed state without acquiring the writer lease, initializing a
    /// directory or repairing either journal or snapshot.
    pub(crate) fn snapshot(path: &Path) -> Result<Registry> {
        let _traced = crate::interface::trace::span("state.snapshot");
        #[cfg(unix)]
        let before = stamp::of(path);
        #[cfg(unix)]
        if let Some(state) = before
            .as_ref()
            .and_then(|before| stamp::cached(path, before))
        {
            return Ok(state);
        }
        #[cfg(unix)]
        let outcome = settled(
            before.clone(),
            || Self::snapshot_once(path),
            || stamp::of(path),
            READ_RACE_LIMIT,
        );
        #[cfg(not(unix))]
        let outcome = Self::snapshot_once(path);
        // Only state read while nothing changed is kept for later reads.
        #[cfg(unix)]
        if let (Ok(state), Some(before)) = (&outcome, before)
            && stamp::of(path).as_ref() == Some(&before)
        {
            stamp::remember(path, before, state);
        }
        outcome
    }

    fn snapshot_once(path: &Path) -> Result<Registry> {
        match fs::symlink_metadata(path) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(Registry::default());
            }
            Err(error) => return Err(error.into()),
            Ok(_) => private_directory(path)?,
        }
        let native_identity = transient_identity(path)?;
        #[cfg(unix)]
        if fs::metadata(path)?.permissions().mode() & 0o077 != 0 {
            return Err(Error::new(
                "private_permissions",
                "Hub-owned directories must have mode 0700",
            ));
        }
        // A manager that is still starting, or failed to, leaves its log here.
        if !path.join("format.json").try_exists()? {
            require_uninitialized(path)?;
            return Ok(Registry::default());
        }
        let format = format_at(path)?;
        let (registry, journal) = format.files()?;
        let snapshot = read(&state_path(path, registry)?)?;
        let journal = read(&state_path(path, journal)?)?;
        let entry = journal::replay_version(&format.root_id, &snapshot, &journal, format.version)?;
        if transient_identity(path)? != native_identity {
            return Err(Error::new(
                "path_replaced",
                "data root changed during inspection",
            ));
        }
        let mut state = entry.state;
        portability::view(path, &mut state)?;
        Ok(state)
    }

    /// Opens project state for an in-process owner, which takes the project's
    /// kernel lease itself and keeps it until the store drops.
    #[cfg(unix)]
    pub(crate) fn open(path: &Path) -> Result<Self> {
        let root = prepare(path)?;
        let lease = super::manager::admission::acquire(&root)?;
        Self::open_with(&root, Arc::new(lease), OwnerMode::InProcess)
    }

    /// Opens project state for a manager whose process holds `lease`; the
    /// manager's driver releases it after every obligation settles.
    #[cfg(unix)]
    pub(crate) fn open_leased(path: &Path, lease: &Arc<Lease>) -> Result<Self> {
        Self::open_with(&prepare(path)?, Arc::clone(lease), OwnerMode::Manager)
    }

    #[expect(
        clippy::too_many_lines,
        reason = "Writer locks, replay, transfer admission and capability publication form one ordered startup boundary"
    )]
    #[cfg(unix)]
    fn open_with(root: &Path, lease: Arc<Lease>, owner_mode: OwnerMode) -> Result<Self> {
        let _traced = crate::interface::trace::span("state.open");
        let root = root.to_owned();
        let native_identity = identity(&root)?;
        let instance_lease = crate::integrations::mcp_project::lock_entries(&root).map_err(|_| {
            Error::new(
                "project_busy",
                "another writer owns this state directory, possibly through its previous location",
            )
        })?;
        if !identity(&root)?.matches(&native_identity) {
            return Err(Error::new(
                "path_replaced",
                "state directory changed while acquiring its writer lock",
            ));
        }
        let format_path = root.join("format.json");
        if !format_path.exists() {
            initialize(&root)?;
        }
        let mut format = format_at(&root)?;
        let (registry, journal) = format.files()?;
        let mut registry_path = state_path(&root, registry)?;
        let mut journal_path = state_path(&root, journal)?;
        let record_directory = |journal: &Path| {
            records_dir::Directory::open(
                &root,
                &native_identity,
                journal.parent().expect("state path has a parent"),
            )
        };
        let mut records = record_directory(&journal_path)?;
        let snapshot = records.read(&registry_path)?;
        let journal = records.read(&journal_path)?;
        // An earlier format is recovered in memory and converted below into a
        // new record set; its own files stay as they are.
        let replayed = if format.version == VERSION {
            journal::replay_for_write(&format.root_id, &snapshot, &journal)?
        } else {
            journal::Replay {
                entry: journal::replay_version(
                    &format.root_id,
                    &snapshot,
                    &journal,
                    format.version,
                )?,
                checkpoint_bytes: 0,
            }
        };
        let mut entry = replayed.entry;
        let mut checkpoint_bytes = replayed.checkpoint_bytes;
        let mut journal_bytes = journal.len();
        if entry
            .state
            .handover
            .as_ref()
            .is_some_and(|r| r.root_id != format.root_id)
        {
            return Err(Error::new(
                "handover_state",
                "transfer belongs to another root",
            ));
        }
        super::manager::handover::writer_admission(&root, &entry.state)?;
        let migrated = portability::migrate(&root, &mut format, &mut entry)?;
        if migrated {
            if !identity(&root)?.matches(&native_identity) {
                return Err(Error::new(
                    "path_replaced",
                    "state directory changed during migration",
                ));
            }
            let mut checkpoint = journal::checkpoint(&entry)?;
            checkpoint.push(b'\n');
            checkpoint_bytes = checkpoint.len();
            journal_bytes = checkpoint.len();
            format = checkpoint_set(&root, &format, &entry, &checkpoint)?;
            let (registry, journal) = format.files()?;
            registry_path = state_path(&root, registry)?;
            journal_path = state_path(&root, journal)?;
            records = record_directory(&journal_path)?;
        }
        directory(&root.join("workspaces"))?;
        remove_interrupted_writes(&root);
        let mut state = entry.state;
        let stored_node_plans = state.node_plans.clone();
        {
            let _traced = crate::interface::trace::span("state.resolve");
            portability::resolve(super::project::root_of(&root), &mut state)?;
        }
        let resolved_node_plans = state.node_plans.clone();
        if migrated {
            portability::relink(&root, &format.root_id, &state);
        }
        let capability = claim_capability(&root)?;
        // Every writer brings the per-user checkout record up to date, so
        // existing workspaces are listed on the next ordinary run.
        super::checkouts::publish(&root, &format.root_id, &state);
        let versions = Versions::new(Version {
            state: state.clone(),
            root: root.clone(),
            root_id: format.root_id.clone(),
            poisoned: false,
        });
        Ok(Self {
            writer: writer::Writer::new(journal_path.clone(), versions.clone(), Some(records)),
            background: None,
            background_checkpoints: !cfg!(test),
            versions,
            root,
            root_id: format.root_id,
            state,
            stored_node_plans,
            resolved_node_plans,
            poisoned: false,
            handover_fenced: false,
            native_identity,
            capability,
            digest: entry.digest,
            previous: entry.previous,
            entries: if migrated {
                1
            } else {
                memchr::memchr_iter(b'\n', &journal).count()
            },
            checkpoint_bytes,
            journal_bytes,
            compact_from: None,
            history_due: std::collections::BTreeSet::new(),
            registry_path,
            journal_path,
            lease: Some(lease),
            instance_lease: Some(instance_lease),
            owner: None,
            owner_mode,
        })
    }

    /// Keeps `pins` holding the manager while the committed state has
    /// unfinished work that `manager` owns; every later commit updates it.
    #[cfg(unix)]
    pub(crate) fn pin_owned_work(&mut self, pins: &Arc<Pins>, manager: String) -> Result<()> {
        let owned = owns_work(&self.state, &manager, self.owner_mode);
        self.owner = Some((Arc::clone(pins), manager));
        pins.set(Pin::State, owned)
    }

    /// Rewrites the closed state at `root` as format `version`: its
    /// committed registry as one checkpoint, as that format's writer left
    /// it, for conversion tests.
    #[cfg(test)]
    #[cfg(unix)]
    pub(crate) fn rewrite_as_format(root: &Path, version: u32) {
        let mut store = Self::open(root).unwrap();
        store.compact();
        drop(store);
        let marker = root.join("format.json");
        let mut format: Format = decode(&read(&marker).unwrap()).unwrap();
        let (registry, _) = format.files().unwrap();
        let registry = state_path(root, registry).unwrap();
        let mut entry: Entry = decode(&read(&registry).unwrap()).unwrap();
        assert!(
            entry.state.history.is_empty(),
            "earlier formats have no history"
        );
        entry.version = version;
        entry.state.version = version;
        let mut checkpoint = journal::checkpoint(&entry).unwrap();
        checkpoint.push(b'\n');
        format.version = version;
        checkpoint_set(root, &format, &entry, &checkpoint).unwrap();
    }

    /// The registry with every workspace's retained history, for tests that
    /// inspect records after they settled. Its callers admit runs, which needs
    /// the native process runtime.
    #[cfg(test)]
    #[cfg(target_os = "macos")]
    pub(crate) fn retained_state(&self) -> Registry {
        let mut bundles = Vec::new();
        for workspace in self.state.workspaces.keys() {
            bundles.extend(history::retained(&self.state, &self.root, workspace).unwrap());
        }
        history::overlay(&self.state, &bundles)
    }

    /// Where this store publishes each committed version.
    pub(crate) fn versions(&self) -> Versions {
        self.versions.clone()
    }

    /// Compacts when the journal's tail has outgrown its checkpoint and every
    /// queued entry is durable, so the registry in memory is the journal's.
    pub(super) fn compact_if_due(&mut self) {
        self.install_checkpoint(false);
        if !self.can_checkpoint() {
            return;
        }
        // Memory equals the journal only once every queued entry is durable.
        if !self.history_due.is_empty() {
            for workspace in std::mem::take(&mut self.history_due) {
                if let Err(error) = history::compact(&self.state, &self.root, &workspace) {
                    eprintln!("hub manager: history segment kept as it is: {error}");
                }
            }
        }
        let due = self.compact_from.map_or_else(
            || compaction_due(self.journal_bytes, self.checkpoint_bytes, &self.state),
            |entries| self.entries >= entries,
        );
        if self.background.is_none() && self.entries > 1 && due {
            self.compact_from = None;
            if self.background_checkpoints {
                self.start_checkpoint();
            } else {
                self.compact();
            }
        }
    }

    /// Starts a new journal once the registry dropped records its opening
    /// checkpoint still holds. Every command without a manager replays that
    /// checkpoint, so waiting for the tail to outgrow it would keep them slow.
    pub(crate) fn renew_checkpoint(&mut self) {
        self.compact_from.get_or_insert(0);
        self.compact_if_due();
    }

    fn can_checkpoint(&self) -> bool {
        self.lease.is_some()
            && !self.handover_fenced
            && !self.poisoned
            && self.writer.failed().is_none()
            && self.writer.idle()
    }

    fn refresh_owner(&self) {
        if let Some((pins, manager)) = &self.owner
            && let Err(error) =
                pins.set(Pin::State, owns_work(&self.state, manager, self.owner_mode))
        {
            eprintln!("hub manager: pinning owned work: {error}");
        }
    }

    /// Whether the state this writer opened is still at the path it opened. A
    /// project moved away while its manager runs, with other state (such as a
    /// copy) put at the old path, fails this check. It is a runtime check of
    /// the open state; nothing about the folder is stored.
    pub(crate) fn opened_here(&self) -> bool {
        identity(&self.root).is_ok_and(|current| current.matches(&self.native_identity))
    }

    /// Commits `state` as the next registry, for tests that build a whole
    /// candidate: its differing records are assigned in place and committed
    /// through [`Store::update`], always as a new entry.
    #[cfg(test)]
    #[cfg(unix)]
    pub(crate) fn commit(&mut self, state: Registry) -> Result<()> {
        self.update_forced(|current| {
            current.assign(state);
            Ok(())
        })
    }

    /// Outcome metadata shares this writer's exclusion, but grants no resource
    /// authority and cannot replace the journaled ownership barrier.
    pub(crate) fn owns_writer(&self) -> bool {
        !self.handover_fenced && self.lease.is_some() && self.instance_lease.is_some()
    }

    pub(crate) fn handover_outcomes(&self, bytes: &[u8]) -> Result<()> {
        self.publish_outcomes(
            "handover-history.json",
            1024 * 1024,
            "handover_history",
            "outcome publication cannot verify its path or capacity",
            bytes,
        )
    }

    pub(crate) fn removal_forgets(&self, bytes: &[u8]) -> Result<()> {
        self.publish_outcomes(
            super::removal::forgets::FILE,
            super::removal::forgets::MAX_BYTES,
            "removal_forgets",
            "forgotten removal outcomes cannot verify path or capacity",
            bytes,
        )
    }

    fn publish_outcomes(
        &self,
        file: &str,
        limit: usize,
        code: &str,
        detail: &str,
        bytes: &[u8],
    ) -> Result<()> {
        if !self.owns_writer() {
            return Err(Error::new(
                "handover_fenced",
                "outcome publication needs the current writer",
            ));
        }
        if !self.opened_here() || self.poisoned || bytes.len() > limit {
            return Err(Error::new(code, detail));
        }
        atomic(&self.root.join(file), bytes)
    }

    #[cfg(unix)]
    pub(crate) fn commit_handover(
        &mut self,
        record: super::manager::handover::Record,
    ) -> Result<()> {
        if self.handover_fenced
            || self
                .state
                .handover
                .as_ref()
                .is_some_and(super::manager::handover::Record::pending)
        {
            return Err(Error::new(
                "handover_state",
                "a transfer already owns this writer",
            ));
        }
        // No checkpoint of this writer outlives its authority.
        self.install_checkpoint(true);
        // The fence holds from here even when the commit fails.
        self.handover_fenced = true;
        self.update_unfenced(false, |state| {
            state.handover = Some(record);
            Ok(())
        })
    }

    /// Retained frozen stores cannot publish or retain either writer lock.
    #[cfg(unix)]
    pub(crate) fn release_handover_writer(&mut self) -> Result<()> {
        if !self.handover_fenced {
            return Err(Error::new("handover_state", "writer is not fenced"));
        }
        self.install_checkpoint(true);
        if let Some((pins, _)) = self.owner.take() {
            pins.unpin(&Pin::State);
        }
        self.instance_lease.take();
        self.lease.take();
        Ok(())
    }

    /// Starts a new journal from a checkpoint of the committed state, keeping
    /// the replaced segment as `journal.previous.jsonl`, which replaces the
    /// one before it. Runs before a commit appends, under the writer lease.
    /// It is best effort: the snapshot is saved first, and the journal is the
    /// old segment or the checkpoint at every step, both ending at that
    /// snapshot. A failure before journal replacement defers the next attempt
    /// for another [`COMPACT_AFTER`] entries. A failed directory sync after
    /// replacement fences writes until reopen verifies the journal. Keeping
    /// the replaced segment is best effort.
    pub(super) fn compact(&mut self) {
        if !self.can_checkpoint() {
            return;
        }
        let _traced = crate::interface::trace::span("state.compact");
        match self.checkpoint() {
            Ok(bytes) => {
                self.entries = 1;
                self.checkpoint_bytes = bytes;
                self.journal_bytes = bytes;
                self.compact_from = None;
            }
            Err(error) => self.retry_compaction_later(error),
        }
    }

    fn retry_compaction_later(&mut self, error: impl std::fmt::Display) {
        eprintln!("hub: journal compaction failed: {error}");
        self.compact_from = Some(self.entries.saturating_add(COMPACT_AFTER));
    }

    /// Saves the snapshot of the committed state, then replaces the journal
    /// with its checkpoint. The snapshot can be behind the journal after a
    /// crash between a commit's append and its snapshot write, and replay
    /// needs the snapshot to be an entry of the journal, so it is brought up
    /// to date first.
    fn checkpoint(&mut self) -> Result<usize> {
        let (checkpoint, snapshot) = encode_checkpoint(
            &self.root,
            (&self.root_id, &self.previous, &self.digest),
            &mut self.state,
            &mut self.stored_node_plans,
        )?;
        let records = self.writer.records()?;
        records.atomic(&self.registry_path, &snapshot)?;
        if let Err(error) = records.keep_segment(&self.journal_path) {
            eprintln!("hub: the replaced journal segment was not kept: {error}");
        }
        self.writer
            .replace_checkpoint(&checkpoint, records_dir::Directory::sync_directory)?;
        Ok(checkpoint.len())
    }

    /// Starts a checkpoint of the committed registry on its own thread. The
    /// writer is idle, so the journal on disk ends at this registry; the
    /// thread encodes and fully validates a captured copy, saves the
    /// snapshot, then, with no flush running, replaces the journal with the
    /// checkpoint followed by every entry appended since. Commits continue
    /// meanwhile; the next one adopts the new journal's counters.
    fn start_checkpoint(&mut self) {
        if !self.can_checkpoint() {
            return;
        }
        let root = self.root.clone();
        let chain = (
            self.root_id.clone(),
            self.previous.clone(),
            self.digest.clone(),
        );
        let (mut state, mut plans) = (self.state.clone(), self.stored_node_plans.clone());
        let (registry, journal) = (self.registry_path.clone(), self.journal_path.clone());
        let writer = Arc::clone(&self.writer);
        let captured = self.journal_bytes;
        let spawned = std::thread::Builder::new()
            .name("hub-checkpoint".into())
            .spawn(move || {
                let _traced = crate::interface::trace::span("state.checkpoint");
                let (mut next, snapshot) = encode_checkpoint(
                    &root,
                    (&chain.0, &chain.1, &chain.2),
                    &mut state,
                    &mut plans,
                )?;
                #[cfg(test)]
                writer.pause_checkpoint();
                let records = writer.records()?;
                records.atomic(&registry, &snapshot)?;
                let checkpoint = next.len();
                writer.quiesced(|| {
                    if let Some(error) = writer.failed() {
                        return Err(error);
                    }
                    let current = records.read(&journal)?;
                    let tail = current.get(captured..).ok_or_else(|| {
                        Error::new("journal_changed", "the journal shrank during a checkpoint")
                    })?;
                    next.extend_from_slice(tail);
                    if let Err(error) = records.keep_segment(&journal) {
                        eprintln!("hub: the replaced journal segment was not kept: {error}");
                    }
                    writer.replace_checkpoint(&next, records_dir::Directory::sync_directory)?;
                    Ok(checkpoint)
                })
            });
        match spawned {
            Ok(handle) => {
                self.background = Some(Background {
                    handle,
                    entries: self.entries,
                    bytes: captured,
                });
            }
            Err(error) => self.retry_compaction_later(error),
        }
    }

    /// Adopts a finished background checkpoint's journal; with `wait`, waits
    /// for one still running, as before a fence or closing the store.
    fn install_checkpoint(&mut self, wait: bool) {
        let Some(background) = self
            .background
            .take_if(|background| wait || background.handle.is_finished())
        else {
            return;
        };
        match background.handle.join() {
            Ok(Ok(checkpoint)) => {
                self.entries = self.entries + 1 - background.entries;
                self.journal_bytes = self.journal_bytes + checkpoint - background.bytes;
                self.checkpoint_bytes = checkpoint;
            }
            Ok(Err(error)) => self.retry_compaction_later(error),
            Err(_) => self.retry_compaction_later("the checkpoint thread panicked"),
        }
    }
}

/// A checkpoint being written off the commit path, with the journal's
/// entries and bytes when its registry was captured.
struct Background {
    handle: std::thread::JoinHandle<Result<usize>>,
    entries: usize,
    bytes: usize,
}

/// The journal checkpoint line and snapshot bytes of `state`, the registry
/// at chain position `(root_id, previous, digest)`, after complete
/// validation.
fn encode_checkpoint(
    root: &Path,
    (root_id, previous, digest): (&str, &str, &str),
    state: &mut Registry,
    plans: &mut portability::NodePlans,
) -> Result<(Vec<u8>, Vec<u8>)> {
    let (mut checkpoint, snapshot) =
        portability::with_stored(super::project::root_of(root), state, plans, |state| {
            Ok((
                journal::checkpoint_of(root_id, previous, digest, state)?,
                encode(&Saved {
                    version: VERSION,
                    root_id,
                    previous,
                    state,
                    digest,
                })?,
            ))
        })?;
    checkpoint.push(b'\n');
    Ok((checkpoint, snapshot))
}

#[cfg(test)]
#[cfg(unix)]
thread_local! {
    static CHECKPOINT_STOP: std::cell::Cell<u8> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
#[cfg(unix)]
fn checkpoint_boundary(step: u8) -> Result<()> {
    if CHECKPOINT_STOP.get() == step {
        CHECKPOINT_STOP.set(0);
        return Err(Error::new("injected_interruption", "checkpoint boundary"));
    }
    Ok(())
}

/// Stage a compacted pair before atomically switching the existing format
/// selector. Old registry and journal files remain intact across interruption.
#[cfg(unix)]
fn checkpoint_set(root: &Path, old: &Format, entry: &Entry, journal: &[u8]) -> Result<Format> {
    // Two owned slots bound interrupted staging and repeated legacy upgrades.
    // Always stage into the slot that the format selector does not name.
    let slot = |number| {
        crate::interface::hash::digest(
            format!("{}:automatic-checkpoint:{number}", old.root_id).as_bytes(),
        )[..32]
            .to_owned()
    };
    let first = slot(0);
    let set_id = if old.repair_id.as_ref() == Some(&first) {
        slot(1)
    } else {
        first
    };
    let base = format!("state-sets/{set_id}");
    directory(&root.join("state-sets"))?;
    let folder = root.join(&base);
    directory(&folder)?;
    let owner_path = folder.join("owner.json");
    let claimed = owner_path.try_exists()?;
    if claimed {
        // Earlier formats also recorded the folder's identity; a copy keeps
        // its staging slot, so only the recorded ownership is compared.
        let owner: serde_json::Value = decode(&read(&owner_path)?)?;
        if owner["kind"] != "automatic-checkpoint"
            || owner["root_id"] != old.root_id
            || owner["set_id"] != set_id
        {
            return Err(Error::new(
                "path_replaced",
                "checkpoint staging directory differs",
            ));
        }
    }
    let pending = checkpoint_temporaries(&folder, claimed)?;
    for path in pending {
        fs::remove_file(path)?;
    }
    if !claimed || owner_has_identity(&owner_path)? {
        atomic(
            &owner_path,
            &encode(
                &serde_json::json!({"kind":"automatic-checkpoint","root_id":old.root_id,"set_id":set_id}),
            )?,
        )?;
    }
    #[cfg(test)]
    checkpoint_boundary(1)?;
    for (index, name) in ["authority.json", "content-pins.json"]
        .into_iter()
        .enumerate()
    {
        // Authority extensions described native identities, which format 10
        // no longer records; content pins carry forward.
        let bytes = match (name, &old.repair_id) {
            ("content-pins.json", Some(id)) => {
                read(&state_path(root, &format!("state-sets/{id}/{name}"))?)?
            }
            _ => b"{}".to_vec(),
        };
        atomic(&folder.join(name), &bytes)?;
        #[cfg(test)]
        checkpoint_boundary(2 + u8::try_from(index).expect("two authority files"))?;
        #[cfg(not(test))]
        let _ = index;
    }
    atomic(&folder.join("registry.json"), &encode(entry)?)?;
    #[cfg(test)]
    checkpoint_boundary(4)?;
    atomic(&folder.join("journal.jsonl"), journal)?;
    #[cfg(test)]
    checkpoint_boundary(5)?;
    let format = Format {
        version: old.version,
        root_id: old.root_id.clone(),
        identity: old.identity.clone(),
        files: Some(Files {
            registry: format!("{base}/registry.json"),
            journal: format!("{base}/journal.jsonl"),
        }),
        repair_id: Some(set_id),
    };
    atomic(&root.join("format.json"), &encode(&format)?)?;
    #[cfg(test)]
    checkpoint_boundary(6)?;
    Ok(format)
}

/// Whether a staging slot's owner record carries an earlier format's identity.
#[cfg(unix)]
fn owner_has_identity(path: &Path) -> Result<bool> {
    let owner: serde_json::Value = decode(&read(path)?)?;
    Ok(owner.get("identity").is_some())
}

/// Collect all admissible leftovers before removing any. An unclaimed staging
/// directory can contain only temporaries from its first owner publication.
#[cfg(unix)]
fn checkpoint_temporaries(folder: &Path, owned: bool) -> Result<Vec<PathBuf>> {
    let mut pending = Vec::new();
    for item in fs::read_dir(folder)? {
        let item = item?;
        let name = item.file_name();
        let name = name.to_string_lossy();
        let temporary = name.split_once('.').is_some_and(|(kind, rest)| {
            ["owner", "registry", "journal", "authority", "content-pins"].contains(&kind)
                && rest
                    .strip_suffix(".pending")
                    .is_some_and(super::model::valid_id)
        });
        if temporary && (owned || name.starts_with("owner.")) {
            regular(&item.path())?;
            pending.push(item.path());
        } else if !owned {
            return Err(Error::new(
                "state_file",
                "unowned checkpoint staging directory is not empty",
            ));
        }
    }
    Ok(pending)
}

/// Deletes the temporary files that an interrupted state write leaves in the
/// profile root: `atomic`'s `journal.<id>.pending` and `registry.<id>.pending`
/// copies and compaction's `journal.previous.<id>.pending` link. Only the
/// writer creates them, and it holds the lease while this runs.
#[cfg(unix)]
fn remove_interrupted_writes(root: &Path) {
    let Ok(entries) = fs::read_dir(root) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if (name.starts_with("journal.")
            || name.starts_with("registry.")
            || name.starts_with("format.")
            || name.starts_with("manager.")
            || name.starts_with("removal-forgets."))
            && name.ends_with(".pending")
            && entry.file_type().is_ok_and(|kind| kind.is_file())
        {
            let _ = fs::remove_file(entry.path());
        }
    }
}

/// Read stability does not require persistent-volume capability.
fn transient_identity(path: &Path) -> Result<Identity> {
    private_directory(path)?;
    #[cfg(unix)]
    {
        let metadata = fs::symlink_metadata(path)?;
        Ok(Identity {
            device: metadata.dev(),
            inode: metadata.ino(),
            volume: None,
            birth: None,
        })
    }
    #[cfg(not(unix))]
    Err(Error::new(
        "unsupported_platform",
        "native directory observation unavailable",
    ))
}

/// Checks that `root`, which has no format record, was never initialized: it
/// holds only what the launcher and the in-process lease create first.
fn require_uninitialized(root: &Path) -> Result<()> {
    for entry in fs::read_dir(root).map_err(|cause| Error::io("list", root, &cause))? {
        let entry = entry?;
        let name = entry.file_name();
        if name == STARTUP_LOG || name == "liveness.lock" {
            regular(&entry.path())?;
        } else if name != "manager.lock" {
            let mut error = Error::new(
                "incomplete_state",
                format!(
                    "state format is missing in the nonempty folder {}; no registry was reset",
                    root.display()
                ),
            );
            error
                .context
                .insert("path".into(), root.to_string_lossy().into());
            return Err(error);
        }
    }
    Ok(())
}

#[cfg(unix)]
fn initialize(root: &Path) -> Result<()> {
    require_uninitialized(root)?;
    let root_id = id()?;
    let state = Registry::default();
    let entry = Entry {
        version: VERSION,
        root_id: root_id.clone(),
        previous: String::new(),
        digest: digest(&root_id, "", &state)?,
        state,
    };
    let mut journal = journal::checkpoint(&entry)?;
    journal.push(b'\n');
    atomic(&root.join("journal.jsonl"), &journal)?;
    atomic(&root.join("registry.json"), &encode(&entry)?)?;
    atomic(
        &root.join("format.json"),
        &encode(&Format {
            version: VERSION,
            root_id,
            identity: None,
            files: None,
            repair_id: None,
        })?,
    )
}

/// Validates an administrative rewrite before it is committed, since replay
/// would otherwise refuse the profile; unchanged records are not checked again.
#[cfg(any(unix, debug_assertions))]
pub(crate) fn check_rewrite(state: &Registry, previous: &Registry) -> Result<()> {
    validate_after(state, Some(previous))
}

fn project_valid((id, project): (&String, &super::model::Project)) -> bool {
    super::model::valid_id(id)
        && id == &project.id
        && project
            .label
            .as_deref()
            .is_none_or(|name| super::model::project_name(name).is_ok())
}

fn preparation_lineage_valid(state: &Registry, operation: &super::model::Operation) -> bool {
    operation
        .arguments
        .as_ref()
        .and_then(|args| args.continuation.as_ref())
        .is_none_or(|selection| {
            selection.operation != operation.id
                && state
                    .operations
                    .get(&selection.operation)
                    .is_some_and(|previous| {
                        previous.workspace_id == operation.workspace_id
                            && previous.generation_id == selection.generation
                            && matches!(
                                previous.phase,
                                super::model::Phase::Failed
                                    | super::model::Phase::Cancelled
                                    | super::model::Phase::RecoveryRequired
                            )
                            && previous.cleanup.is_none()
                            && previous.runtime_command.is_none()
                    })
        })
}

fn operation_valid(state: &Registry, (id, operation): (&String, &super::model::Operation)) -> bool {
    use super::model::valid_id;
    valid_id(id)
        && id == &operation.id
        && valid_id(&operation.generation_id)
        && valid_id(&operation.manager_id)
        && state.workspaces.contains_key(&operation.workspace_id)
        && super::root::valid(state, operation)
        && preparation_lineage_valid(state, operation)
        // Registrations and cleanups keep their workspace arguments;
        // runtime operations may reference them through the workspace.
        && (operation.arguments.is_some() || operation.runtime_command.is_some())
}

/// Validates `state`, reusing provider checks from an already validated
/// `previous` state; see [`workspaces_valid`].
fn validate_after(state: &Registry, previous: Option<&Registry>) -> Result<()> {
    use super::model::valid_id;
    super::manager::handover::validate(state, previous)?;
    let valid = state.projects.iter().all(project_valid)
        && workspaces_valid(state, previous)
        && state
            .operations
            .iter()
            .all(|entry| operation_valid(state, entry))
        && cleanup_valid(state)
        && state
            .planning
            .iter()
            .all(|(id, reference)| state.workspaces.contains_key(id) && reference.valid());
    let valid = valid
        && state.requests.iter().all(|(request, operation)| {
            valid_id(request) && state.operations.contains_key(operation)
        })
        && state
            .operations
            .keys()
            .all(|operation| state.requests.get(operation) == Some(operation));
    let valid = valid
        && runtime_records_valid(state)
        && state.operations.values().all(|op| match &op.runtime_id {
            None => {
                op.runtime_command.is_none()
                    || (op.runtime_command.as_deref() == Some("stop_executions")
                        && state.stop_sets.get(&op.id).is_some_and(|executions| {
                            executions.iter().all(|id| {
                                state.executions.executions.get(id).map_or_else(
                                    || retained_execution(state, id, Some(&op.workspace_id)),
                                    |execution| execution.workspace_id == op.workspace_id,
                                )
                            })
                        }))
                    || (op.runtime_command.as_deref() == Some("run_targets")
                        && state
                            .executions
                            .executions
                            .get(&op.generation_id)
                            .is_some_and(|execution| execution.operation_id == op.id))
            }
            Some(id) => state.runs.get(id).is_some_and(|run| {
                op.generation_id == *id
                    && match op.runtime_command.as_deref() {
                        Some("start" | "stop") => run.consumer.is_none(),
                        Some("target") => {
                            run.consumer.is_none()
                                && state.executions.instances.contains_key(id)
                                && run.operation_id == op.id
                        }
                        Some("restart_target") => {
                            op.workspace_id == run.workspace_id
                                && state.executions.instances.contains_key(id)
                                && (op.phase.terminal() || run.restart.as_ref() == Some(&op.id))
                        }
                        // Command operations own exactly their command generation.
                        Some(kind @ ("run" | "exec" | "shell")) => run
                            .consumer
                            .as_ref()
                            .is_some_and(|c| c.kind == kind && run.operation_id == op.id),
                        _ => false,
                    }
            }),
        })
        && state.runs.values().all(|run| {
            run.consumer.as_ref().is_none_or(|consumer| {
                run.ports.is_empty()
                    && run.routes.is_empty()
                    && consumer.binding.as_ref().is_none_or(|binding| {
                        state.runs.get(binding).is_some_and(|bound| {
                            bound.workspace_id == run.workspace_id && bound.consumer.is_none()
                        })
                    })
                    && state
                        .workspaces
                        .get(&run.workspace_id)
                        .is_none_or(|workspace| workspace.runtime_id.as_ref() != Some(&run.id))
            })
        })
        && executions_valid(state)
        && state.stop_sets.iter().all(|(id, _)| {
            state.operations.get(id).is_some_and(|operation| {
                operation.runtime_command.as_deref() == Some("stop_executions")
            })
        })
        && state
            .stop_finished
            .iter()
            .all(|(id, sequence)| state.stop_sets.contains_key(id) && *sequence <= state.sequence)
        && caller_metadata_valid(state)
        && controls_valid(state)
        && history_valid(state);

    if !valid {
        return Err(Error::new(
            "corrupt_state",
            "invalid identities or missing ownership records",
        ));
    }
    Ok(())
}

/// Workspace identities, owners and provider bindings. A provider check depends
/// only on its workspace and operation records, and a Hub plan check compiles the
/// saved repository policy, so an unchanged pair in the already validated
/// `previous` state is not checked again: replay compiles each policy once per
/// change instead of once per entry.
fn workspaces_valid(state: &Registry, previous: Option<&Registry>) -> bool {
    use super::model::valid_id;
    let unchanged = |workspace: &super::model::Workspace, operation: &super::model::Operation| {
        previous.is_some_and(|previous| {
            previous.workspaces.get(&workspace.id) == Some(workspace)
                && previous.operations.get(&workspace.operation_id) == Some(operation)
        })
    };
    state.workspaces.iter().all(|(id, workspace)| {
        valid_id(id)
            && id == &workspace.id
            && valid_id(&workspace.data_id)
            && state.projects.contains_key(&workspace.project_id)
            && state
                .operations
                .get(&workspace.operation_id)
                .is_some_and(|operation| {
                    unchanged(workspace, operation) || provider_valid(workspace, operation)
                })
    })
}

fn caller_metadata_valid(state: &Registry) -> bool {
    state.stop_acknowledgements.iter().all(|id| {
        state.stop_sets.contains_key(id)
            || state.controls.get(id).is_some_and(|record| {
                matches!(
                    record.action,
                    super::manager::control::Action::StopExecution { .. }
                )
            })
    }) && state.execution_hosts.iter().all(|(id, hosts)| {
        state.executions.executions.contains_key(id)
            && hosts.len() <= 128
            && hosts.iter().all(|host| {
                host.execution_id != *id
                    && state
                        .executions
                        .executions
                        .get(&host.execution_id)
                        .map_or_else(
                            || retained_execution(state, &host.execution_id, None),
                            |execution| execution.nodes.contains(&host.generation_id),
                        )
            })
    })
}

/// Whether retained history holds execution `id`, of `workspace` when given:
/// stop sets and caller hosts keep naming an execution moved there until
/// retention retires it.
fn retained_execution(state: &Registry, id: &str, workspace: Option<&str>) -> bool {
    state.history.get(id).is_some_and(|entry| {
        entry.kind == super::model::HistoryKind::Execution
            && workspace.is_none_or(|workspace| entry.workspace_id == workspace)
    })
}

fn executions_valid(state: &Registry) -> bool {
    use super::model::valid_id;
    use crate::features::configuration::graph::TargetKind;
    let same_workspace = |generation: &String, workspace: &String| {
        state
            .executions
            .instances
            .get(generation)
            .is_some_and(|instance| &instance.workspace_id == workspace)
    };
    state.executions.executions.iter().all(|(id, execution)| {
        valid_id(id)
            && id == &execution.id
            && execution
                .configuration_digest
                .as_ref()
                .is_none_or(|digest| {
                    digest.len() == 64
                        && digest
                            .bytes()
                            .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
                })
            && valid_id(&execution.manager_id)
            && !execution.roots.is_empty()
            && state
                .operations
                .get(&execution.operation_id)
                .is_some_and(|operation| {
                    operation.workspace_id == execution.workspace_id
                        && operation.generation_id == *id
                        && operation.runtime_command.as_deref() == Some("run_targets")
                })
            && state.requests.get(id) == Some(&execution.operation_id)
            && execution
                .nodes
                .iter()
                .all(|generation| same_workspace(generation, &execution.workspace_id))
            && execution
                .roots
                .values()
                .all(|generation| execution.nodes.contains(generation))
            && execution.service_references.iter().all(|generation| {
                same_workspace(generation, &execution.workspace_id)
                    && state.executions.instances[generation].kind == TargetKind::Service
            })
    }) && state.executions.instances.iter().all(|(id, instance)| {
        valid_id(id)
            && id == &instance.id
            && state
                .executions
                .executions
                .get(&instance.creator_execution)
                .is_some_and(|execution| {
                    execution.workspace_id == instance.workspace_id
                        && execution.manager_id == instance.manager_id
                        && execution.nodes.contains(id)
                })
            && valid_id(&instance.manager_id)
            && state.runs.get(id).is_some_and(|run| {
                run.workspace_id == instance.workspace_id && run.consumer.is_none()
            })
            && state.node_plans.get(id).is_some_and(|plan| {
                plan.workspace_id == instance.workspace_id
                    && plan.generation_id == *id
                    && plan.services.len() == 1
                    && plan.services.contains_key(&instance.target)
            })
            && instance.dependencies.iter().all(|(generation, condition)| {
                same_workspace(generation, &instance.workspace_id)
                    && match condition {
                        crate::features::configuration::model::Condition::Ready
                        | crate::features::configuration::model::Condition::Started => {
                            state.executions.instances[generation].kind == TargetKind::Service
                        }
                        crate::features::configuration::model::Condition::Completed => {
                            state.executions.instances[generation].kind == TargetKind::Command
                        }
                    }
            })
            && instance.service_references.iter().all(|generation| {
                generation != id
                    && same_workspace(generation, &instance.workspace_id)
                    && state.executions.instances[generation].kind == TargetKind::Service
            })
    }) && state
        .node_plans
        .keys()
        .all(|id| state.executions.instances.contains_key(id))
}

/// Removal/reset operations and tombstones: a tombstone names its successful
/// removal operation and retains no live generation.
fn cleanup_valid(state: &Registry) -> bool {
    use super::model::{Phase, RuntimeState};
    state.operations.values().all(|o| {
        o.cleanup.as_ref().is_none_or(|c| {
            o.runtime_id.is_none()
                && matches!(c.kind.as_str(), "remove" | "reset" | "cleanup")
                && c.digest.is_some() == c.inventory.is_some()
                && (c.digest.is_some() || (c.kind == "remove" && !c.delete_checkout))
                && (!c.delete_checkout || matches!(c.kind.as_str(), "remove" | "cleanup"))
                && (!c.discard_changes || (c.delete_checkout && c.digest.is_some()))
        })
    }) && state.workspaces.values().all(|s| {
        s.removal.as_ref().is_none_or(|t| {
            matches!(t.checkout.as_str(), "retained" | "deleted")
                && state.operations.get(&t.operation_id).is_some_and(|op| {
                    op.workspace_id == s.id
                        && op.phase == Phase::Succeeded
                        && op.cleanup.as_ref().is_some_and(|c| {
                            matches!(c.kind.as_str(), "remove" | "cleanup")
                                && c.delete_checkout == (t.checkout == "deleted")
                        })
                })
                && state
                    .runs
                    .values()
                    .all(|run| run.workspace_id != s.id || run.state == RuntimeState::Stopped)
        })
    })
}

fn runtime_valid(state: &Registry, run: &crate::execution::process::model::Run) -> bool {
    use super::model::{RuntimeState, valid_id};
    run.attempt.is_none_or(|attempt| (1..=3).contains(&attempt))
        && run.previous_generation.as_ref().is_none_or(|previous| {
            state.runs.get(previous).is_some_and(|r| {
                r.next_generation.as_ref() == Some(&run.id)
                    && r.workspace_id == run.workspace_id
                    && r.attempt
                        .zip(run.attempt)
                        .is_some_and(|(before, after)| before.checked_add(1) == Some(after))
            })
        })
        && run.next_generation.as_ref().is_none_or(|next| {
            state.runs.get(next).is_some_and(|r| {
                r.previous_generation.as_ref() == Some(&run.id)
                    && r.workspace_id == run.workspace_id
                    && run.state == RuntimeState::Stopped
                    && run.ports_released
                    && run
                        .attempt
                        .zip(r.attempt)
                        .is_some_and(|(before, after)| before.checked_add(1) == Some(after))
            })
        })
        && run.ports.iter().all(|(name, p)| {
            name == &p.name
                && p.port > 0
                && p.address == "127.0.0.1"
                && p.workspace_id == run.workspace_id
                && p.generation_id == run.id
                && valid_id(&p.root_id)
                && valid_id(&p.token)
        })
        && run
            .endpoints
            .keys()
            .all(|name| run.ports.contains_key(name))
}

fn provider_valid(
    workspace: &super::model::Workspace,
    operation: &super::model::Operation,
) -> bool {
    // A registration keeps its arguments; only command operations reference them.
    let Some(arguments) = &operation.arguments else {
        return false;
    };
    if arguments
        .selection
        .as_ref()
        .is_some_and(|selection| !selection.valid(arguments))
    {
        return false;
    }
    if operation.workspace_id != workspace.id {
        return false;
    }
    if let Some(gate) = &arguments.gate {
        return arguments.git.is_none()
            && workspace.provider == "gate"
            && workspace.git_receipt.is_none()
            && workspace.git_directory.is_none()
            && gate.destination == arguments.checkout.path
            && workspace.checkout.path == gate.destination
            && workspace.gate_receipt.as_ref().is_none_or(|receipt| {
                receipt.location == workspace.checkout
                    && gate
                        .branch
                        .as_ref()
                        .is_none_or(|branch| branch == &receipt.branch)
            });
    }
    if workspace.gate_receipt.is_some() {
        return false;
    }
    match &arguments.git {
        None => {
            workspace.provider == "directory"
                && workspace.git_receipt.is_none()
                && workspace.git_directory.is_none()
                && workspace.checkout == arguments.checkout
        }
        Some(intent) => {
            workspace.provider == "git"
                && intent.source == arguments.project
                && intent.destination == workspace.checkout.path
                && intent.destination == arguments.checkout.path
                && workspace
                    .git_directory
                    .as_ref()
                    .is_none_or(|directory| directory == &workspace.checkout)
                && workspace.git_receipt.as_ref().is_none_or(|receipt| {
                    workspace.git_directory.as_ref() == Some(&receipt.directory)
                        && receipt.common == intent.common
                        && receipt.commit == intent.commit
                        && receipt.branch == intent.branch
                })
        }
    }
}

fn runtime_records_valid(state: &Registry) -> bool {
    use super::model::valid_id;
    if !super::closure::valid(state) {
        return false;
    }
    state.runs.iter().all(|(id, run)| {
        valid_id(id)
            && id == &run.id
            && runtime_valid(state, run)
            && state.workspaces.contains_key(&run.workspace_id)
            && run.restart.as_ref().is_none_or(|id| {
                state.operations.get(id).is_some_and(|op| {
                    op.runtime_id.as_ref() == Some(&run.id)
                        && op.runtime_command.as_deref() == Some("restart_target")
                        && matches!(
                            op.phase,
                            super::model::Phase::Accepted | super::model::Phase::EffectPending
                        )
                })
            })
            && state.operations.get(&run.operation_id).is_some_and(|op| {
                op.workspace_id == run.workspace_id
                    && (op.runtime_id.as_ref() == Some(id)
                        || (run.state == super::model::RuntimeState::Stopped
                            && run.next_generation.as_ref().is_some_and(|next| {
                                state.runs.get(next).is_some_and(|r| {
                                    r.previous_generation.as_ref() == Some(id)
                                        && r.workspace_id == run.workspace_id
                                })
                            })))
            })
            && run.services.iter().all(|(name, service)| {
                service.report.as_ref().is_none_or(|report| {
                    report.generation_id == *id
                        && report.service == *name
                        && service.guard.as_ref() == Some(&report.guard)
                })
            })
    }) && state.workspaces.values().all(|workspace| {
        workspace.runtime_id.as_ref().is_none_or(|id| {
            state
                .runs
                .get(id)
                .is_some_and(|run| run.workspace_id == workspace.id)
        })
    })
}

/// Retained history names its workspace and bundle, and no ID it holds is
/// also a live record's: moving a record out of the registry removes it.
fn history_valid(state: &Registry) -> bool {
    use super::model::valid_id;
    state.history.iter().all(|(id, entry)| {
        valid_id(id)
            && valid_id(&entry.bundle)
            && state.workspaces.contains_key(&entry.workspace_id)
            && !state.requests.contains_key(id)
            && !state.operations.contains_key(id)
            && !state.executions.executions.contains_key(id)
            && !state.runs.contains_key(id)
    })
}

fn controls_valid(state: &Registry) -> bool {
    use super::model::valid_id;
    state.controls.iter().all(|(id, record)| {
        valid_id(id)
            && id == &record.request_id
            && valid_id(&record.manager_id)
            && !state.requests.contains_key(id)
            && match &record.action {
                super::manager::control::Action::StopExecution {
                    execution,
                    manager_id,
                } => state
                    .executions
                    .executions
                    .get(execution)
                    .is_some_and(|execution| &execution.manager_id == manager_id),
                super::manager::control::Action::RecoverGeneration {
                    generation,
                    operation,
                } => state
                    .runs
                    .get(generation)
                    .is_some_and(|run| &run.operation_id == operation),
                super::manager::control::Action::RetireIfEmpty { manager_id } => {
                    valid_id(manager_id) && manager_id == &record.manager_id
                }
                _ => false,
            }
    })
}

#[cfg(all(test, unix))]
mod tests {
    use super::{Error, Registry, settled};
    use std::{cell::Cell, time::Duration};

    #[test]
    fn a_large_checkpoint_compacts_before_the_journal_limit_refuses_commits() {
        use super::{MAX_STATE, MIN_JOURNAL_TAIL, compaction_due, journal_room};
        let state = Registry::default();
        let mib = 1024 * 1024;
        // A small registry waits until its tail outgrows the checkpoint.
        assert!(!compaction_due(3 * mib, 2 * mib, &state));
        assert!(compaction_due(5 * mib, 2 * mib, &state));
        // A checkpoint near half the limit compacts while commits still fit,
        // long before its tail could outgrow it.
        let checkpoint = 30 * mib;
        let journal = checkpoint + 20 * mib;
        assert!(journal_room(journal, &state, mib).is_ok());
        assert!(compaction_due(journal, checkpoint, &state));
        assert!(!compaction_due(checkpoint + 2 * mib, checkpoint, &state));
        // A tail too small to reclaim anything is never due.
        assert!(!compaction_due(
            MAX_STATE - mib,
            MAX_STATE - mib - MIN_JOURNAL_TAIL,
            &state
        ));
    }

    #[test]
    fn queued_registrations_reserve_no_journal_room_until_their_effects_begin() {
        use super::super::model::{Operation, Phase};
        use super::{MAX_STATE, journal_room, promised_outcomes};
        // One more than the outcome reservations the journal could hold.
        let count = MAX_STATE / (3 * 16384) + 1;
        let mut state = Registry::default();
        for index in 0..count {
            let id = format!("{index:032x}");
            state.operations.insert(
                id.clone(),
                Operation {
                    id: id.clone(),
                    workspace_id: id.clone(),
                    generation_id: id,
                    manager_id: "manager".into(),
                    arguments: None,
                    phase: Phase::Accepted,
                    cancellation_requested: false,
                    detail: None,
                    message: None,
                    failure_context: std::collections::BTreeMap::new(),
                    checkout_hooks: None,
                    checkout_agent_setup: None,
                    checkout_agent_setup_reason: None,
                    runtime_id: None,
                    runtime_command: None,
                    root_workspace: None,
                    cleanup: None,
                },
            );
        }
        assert_eq!(promised_outcomes(&state), 0);
        assert!(journal_room(0, &state, 1024).is_ok());
        // An accepted runtime invocation has admitted its execution and keeps
        // its reservation.
        let invocation = format!("{:032x}", 0);
        state
            .operations
            .get_mut(&invocation)
            .unwrap()
            .runtime_command = Some("run_targets".into());
        assert_eq!(promised_outcomes(&state), 1);
        // Registrations whose effects began reserve their outcomes again.
        for index in 0..count {
            state
                .operations
                .get_mut(&format!("{index:032x}"))
                .unwrap()
                .phase = Phase::EffectPending;
        }
        assert_eq!(promised_outcomes(&state), count);
        assert_eq!(
            journal_room(0, &state, 1024).unwrap_err().code,
            "journal_limit"
        );
    }

    #[test]
    fn inspection_store_never_takes_the_writer_lease_repairs_files_or_commits() {
        let temp = assert_fs::TempDir::new().unwrap();
        let writer = super::Store::open(&temp.path().join("state")).unwrap();
        let pending = writer.root.join("registry.inspection-fixture.pending");
        std::fs::write(&pending, "retained partial write").unwrap();
        let before = std::fs::read(&writer.journal_path).unwrap();
        let mut frozen = super::Store::inspection(&writer.root).unwrap();
        let state = frozen.state.clone();
        assert_eq!(frozen.commit(state).unwrap_err().code, "read_only");
        frozen.compact();
        assert_eq!(std::fs::read(&writer.journal_path).unwrap(), before);
        assert_eq!(
            std::fs::read_to_string(pending).unwrap(),
            "retained partial write"
        );
    }

    fn corrupt() -> super::Result<Registry> {
        Err(Error::new(
            "corrupt_state",
            "snapshot is not a journal entry",
        ))
    }

    #[test]
    fn a_read_racing_a_commit_is_retried_while_the_files_change() {
        // More refusals than the quiet retries allow, each over changed files.
        let mut reads = std::iter::repeat_with(corrupt)
            .take(super::QUIET_RETRIES + 3)
            .chain([Ok(Registry::default())]);
        let stamps = Cell::new(0);
        let outcome = settled(
            0,
            || reads.next().expect("only the planned reads"),
            || {
                stamps.set(stamps.get() + 1);
                stamps.get()
            },
            Duration::from_secs(10),
        );
        assert!(outcome.is_ok());
        assert!(reads.next().is_none());
    }

    #[test]
    fn a_refusal_over_unchanged_files_ends_after_the_quiet_retries() {
        let reads = Cell::new(0);
        let outcome = settled(
            0,
            || {
                reads.set(reads.get() + 1);
                corrupt()
            },
            || 0,
            Duration::from_secs(10),
        );
        assert_eq!(outcome.expect_err("refused").code, "corrupt_state");
        assert_eq!(reads.get(), super::QUIET_RETRIES + 1);
        // Other errors are never retried, even while the files change.
        let other = settled(
            0,
            || Err(Error::new("state_version", "unsupported")),
            || 1,
            Duration::from_secs(10),
        );
        assert_eq!(other.expect_err("refused").code, "state_version");
    }

    #[test]
    fn a_read_waits_for_initialization_that_no_stamp_shows() {
        let incomplete = || Err(Error::new("incomplete_state", "format is missing"));
        let mut reads = std::iter::repeat_with(incomplete)
            .take(super::QUIET_RETRIES + 3)
            .chain([Ok(Registry::default())]);
        let outcome = settled(
            0,
            || reads.next().expect("only the planned reads"),
            || 0,
            Duration::from_secs(10),
        );
        assert!(outcome.is_ok());
        let abandoned = settled(0, incomplete, || 0, Duration::ZERO);
        assert_eq!(abandoned.expect_err("refused").code, "incomplete_state");
    }

    #[test]
    fn retrying_ends_at_its_limit_while_the_files_keep_changing() {
        let stamps = Cell::new(0);
        let outcome = settled(
            0,
            corrupt,
            || {
                stamps.set(stamps.get() + 1);
                stamps.get()
            },
            Duration::ZERO,
        );
        assert_eq!(outcome.expect_err("refused").code, "corrupt_state");
    }
}
