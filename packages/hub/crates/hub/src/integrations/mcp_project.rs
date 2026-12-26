//! Owns safe, bounded project file publication, including the flush every
//! durable Hub write receives, the project writer locks, and the configured
//! project view app provisioning uses.

pub(crate) use crate::workspaces::storage::{sync, sync_directory};
#[cfg(unix)]
use anyhow::Context;
use anyhow::{Result, bail, ensure};
use fs2::FileExt;
use std::{
    fs::{self, File, OpenOptions, TryLockError},
    io::{Read, Write},
    path::{Component, Path, PathBuf},
};

const LIMIT: u64 = 1024 * 1024;

/// A configured project with the native clients its effective agent selection enables.
pub(crate) struct Project {
    pub(crate) root: PathBuf,
    pub(crate) clients: Vec<crate::integrations::native_client::Client>,
    /// The resolved agent configuration root and its selected source folder.
    pub(crate) sources: crate::integrations::agent_config::layout::Root,
    configuration: Vec<u8>,
}

pub(crate) struct Lease(File);

impl Drop for Lease {
    fn drop(&mut self) {
        let _ = FileExt::unlock(&self.0);
    }
}

/// An exclusive lock on a project's agent MCP entries, held from reading their
/// shared project ID to writing them, so two commands cannot each create one.
/// It locks the project directory itself and creates no file. Released on drop.
pub(crate) struct EntriesLock(Option<File>);

impl Drop for EntriesLock {
    fn drop(&mut self) {
        if let Some(file) = &self.0 {
            let _ = FileExt::unlock(file);
        }
    }
}

/// Take the lock on `root`'s MCP entries without waiting: a command holding it
/// may be waiting for its user, so another one is refused instead.
#[cfg(unix)]
pub(crate) fn lock_entries(root: &Path) -> Result<EntriesLock> {
    let dir = File::open(root).with_context(|| format!("Open {}", root.display()))?;
    dir.try_lock_exclusive().map_err(|_| {
        anyhow::anyhow!(
            "Another Hub command is changing this project's MCP entries; let it finish, then retry"
        )
    })?;
    Ok(EntriesLock(Some(dir)))
}

/// Directory locking is unavailable on non-Unix hosts. Publication still checks
/// reviewed file contents, but concurrent MCP writers are not serialized there.
#[cfg(not(unix))]
#[expect(clippy::unnecessary_wraps, reason = "matches the Unix signature")]
pub(crate) fn lock_entries(_root: &Path) -> Result<EntriesLock> {
    Ok(EntriesLock(None))
}

impl Project {
    /// Discover and resolve the agent configuration from `start`; an explicit
    /// root is used exactly, and an explicit `marker` (`--agent-config`)
    /// replaces source-location discovery within it.
    pub(crate) fn discover(start: &Path, explicit: bool, marker: Option<&Path>) -> Result<Self> {
        use crate::integrations::agent_config::sources::Snapshot;
        use crate::integrations::agent_config::{discovery, resolve};
        let root = discovery::discover(start, explicit, marker)?;
        let effective = resolve::resolve(Snapshot::capture(&root)?)?;
        let clients = effective
            .agents
            .chosen
            .iter()
            .filter_map(|id| match id.as_str() {
                "claude" => Some(crate::integrations::native_client::Client::Claude),
                "codex" => Some(crate::integrations::native_client::Client::Codex),
                _ => None,
            })
            .collect();
        Ok(Self {
            root: root.path.clone(),
            sources: root,
            clients,
            configuration: effective.snapshot.config.bytes,
        })
    }

    pub(crate) fn revalidate(&self) -> Result<()> {
        ensure!(
            read(&self.root, &self.sources.config())?.as_deref()
                == Some(self.configuration.as_slice()),
            "Hub agent configuration changed during review; rerun before applying this plan"
        );
        Ok(())
    }

    pub(crate) fn lease(&self) -> Result<Lease> {
        lease(&self.root)
    }
}

/// The project's configuration write lease, refused while another Hub command holds it.
pub(crate) fn lease(root: &Path) -> Result<Lease> {
    try_lease(root, Path::new(".hub/local/write.lock"))?
        .ok_or_else(|| anyhow::anyhow!("Another Hub command owns this project's write lease"))
}

/// A separate publication ledger can share safe lock-file handling without
/// contending with configuration writes. None means ordinary lock contention.
pub(crate) fn try_lease(root: &Path, relative: &Path) -> Result<Option<Lease>> {
    prepare_local(root)?;
    let path = checked(root, relative)?;
    let file = private_options()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(path)?;
    match file.try_lock() {
        Ok(()) => Ok(Some(Lease(file))),
        Err(TryLockError::WouldBlock) => Ok(None),
        Err(TryLockError::Error(error)) => Err(error.into()),
    }
}

/// The lease at `relative` in `root`, waiting while another process holds
/// it. Only for leases held across short file work, never across a person's
/// answer or a subprocess.
pub(crate) fn wait_lease(root: &Path, relative: &Path) -> Result<Lease> {
    prepare_local(root)?;
    let path = checked(root, relative)?;
    let file = private_options()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(path)?;
    file.lock_exclusive()?;
    Ok(Lease(file))
}

/// Creates `.hub/local/` in `root`, owner-private and ignored by Git, refusing a
/// conflicting ignore file. It holds runtime state, leases and publication
/// records wherever the authoring sources are.
pub(crate) fn prepare_local(root: &Path) -> Result<()> {
    prepare_private(root, Path::new(".hub/local"))
}

/// Creates `folder` (relative to `root`) owner-private and ignored by Git, as
/// for `.hub/local/`; a relocated source tree's private layer uses it.
pub(crate) fn prepare_private(root: &Path, folder: &Path) -> Result<()> {
    // Publication's temporary file is named by process, so writers in one
    // process take turns; other processes race safely below.
    static PREPARING: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _turn = PREPARING
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    ensure_directory(root, folder)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        ensure!(
            fs::metadata(root.join(folder))?
                .permissions()
                .mode()
                .trailing_zeros()
                >= 6,
            "{} must be private (owner permissions only)",
            folder.display()
        );
    }
    let ignore = folder.join(".gitignore");
    ensure!(
        read(root, &ignore)?.is_none_or(|bytes| bytes == b"*\n"),
        "Existing {} must ignore all local state; preserve it and resolve the conflict",
        ignore.display()
    );
    // Racing first writers publish the same bytes; one winning is success.
    match publish(root, &ignore, b"*\n", false) {
        Err(_) if read(root, &ignore)?.as_deref() == Some(b"*\n".as_slice()) => Ok(()),
        outcome => outcome,
    }
}

fn private_options() -> OpenOptions {
    #[cfg_attr(
        not(unix),
        expect(unused_mut, reason = "only Unix sets a mode and the no-follow flag")
    )]
    let mut options = OpenOptions::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600).custom_flags(nix::libc::O_NOFOLLOW);
    }
    options
}

/// `relative` under `root`, refusing `..`, absolute parts and linked components.
pub(crate) fn checked(root: &Path, relative: &Path) -> Result<PathBuf> {
    let mut path = root.to_path_buf();
    for component in relative.components() {
        let Component::Normal(part) = component else {
            bail!("Unsafe project path");
        };
        path.push(part);
        match path.symlink_metadata() {
            Ok(meta) => ensure!(
                !meta.file_type().is_symlink(),
                "Refusing linked project path: {}",
                relative.display()
            ),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
    }
    Ok(path)
}

/// Creates the missing folders of `relative` under `root`, owner-private.
pub(crate) fn ensure_directory(root: &Path, relative: &Path) -> Result<()> {
    let mut current = PathBuf::new();
    for part in relative.components() {
        current.push(part);
        let path = checked(root, &current)?;
        if !path.exists() {
            #[cfg_attr(not(unix), expect(unused_mut, reason = "only Unix sets a mode"))]
            let mut builder = fs::DirBuilder::new();
            #[cfg(unix)]
            {
                use std::os::unix::fs::DirBuilderExt;
                builder.mode(0o700);
            }
            match builder.create(&path) {
                Err(error) if error.kind() != std::io::ErrorKind::AlreadyExists => {
                    return Err(error.into());
                }
                _ => {}
            }
        }
        ensure!(path.is_dir(), "Project output parent is not a directory");
    }
    Ok(())
}

pub(crate) fn read(root: &Path, relative: &Path) -> Result<Option<Vec<u8>>> {
    read_bounded(root, relative, LIMIT)
}

/// A private authoring file, which must have owner-only permissions in any
/// source tree, not only under `.hub/local`.
pub(crate) fn read_private(root: &Path, relative: &Path) -> Result<Option<Vec<u8>>> {
    read_checked(root, relative, LIMIT, true)
}

/// State ledgers use their own bound rather than the source-file limit.
pub(crate) fn read_bounded(root: &Path, relative: &Path, limit: u64) -> Result<Option<Vec<u8>>> {
    read_checked(root, relative, limit, relative.starts_with(".hub/local"))
}

fn read_checked(
    root: &Path,
    relative: &Path,
    limit: u64,
    #[cfg_attr(not(unix), expect(unused_variables, reason = "only Unix checks modes"))]
    private: bool,
) -> Result<Option<Vec<u8>>> {
    let path = checked(root, relative)?;
    let mut options = private_options();
    // Opening a FIFO for reading blocks until a writer appears; without
    // O_NONBLOCK a FIFO in place of a source file hangs the caller before the
    // regular-file check below can refuse it. Regular-file reads ignore it.
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_NONBLOCK);
    }
    let file = match options.read(true).open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    ensure!(
        file.metadata()?.is_file(),
        "Project source is not a regular file"
    );
    #[cfg(unix)]
    if private {
        use std::os::unix::fs::PermissionsExt;
        ensure!(
            file.metadata()?.permissions().mode().trailing_zeros() >= 6,
            "Local Hub state must have owner-only permissions"
        );
    }
    let mut bytes = Vec::new();
    file.take(limit + 1).read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() as u64 <= limit,
        "Project source exceeds size limit"
    );
    Ok(Some(bytes))
}

pub(crate) fn publish(root: &Path, relative: &Path, bytes: &[u8], replace: bool) -> Result<()> {
    publish_bounded(root, relative, bytes, replace, LIMIT)
}

/// Read and write with the same bound; never publish a file we cannot reread.
pub(crate) fn publish_bounded(
    root: &Path,
    relative: &Path,
    bytes: &[u8],
    replace: bool,
    limit: u64,
) -> Result<()> {
    let before = read_bounded(root, relative, limit)?;
    if !replace && before.is_some() {
        return Ok(());
    }
    publish_replacing(root, relative, bytes, before.as_deref(), limit)
}

/// Replace the file only while it still holds `expected`, the bytes the
/// caller read and changed (`None` when it was absent). A shared file can
/// change between that read and this write; checking a fresh read instead
/// would overwrite the other writer's change with the caller's older copy.
pub(crate) fn publish_replacing(
    root: &Path,
    relative: &Path,
    bytes: &[u8],
    expected: Option<&[u8]>,
    limit: u64,
) -> Result<()> {
    ensure!(
        bytes.len() as u64 <= limit,
        "Project output exceeds size limit"
    );
    if let Some(parent) = relative.parent() {
        ensure_directory(root, parent)?;
    }
    let target = checked(root, relative)?;
    let temporary = target.with_extension(format!("hub-{}.tmp", std::process::id()));
    let mut file = private_options()
        .write(true)
        .create_new(true)
        .open(&temporary)?;
    let result = (|| -> Result<()> {
        file.write_all(bytes)?;
        sync(&file)?;
        ensure!(
            read_bounded(root, relative, limit)?.as_deref() == expected,
            "Project file changed during publication: {}",
            relative.display()
        );
        fs::rename(&temporary, &target)?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(temporary);
    }
    result
}

#[cfg(test)]
mod tests;
