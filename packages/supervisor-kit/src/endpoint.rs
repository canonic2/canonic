//! Private roots, peer credentials, kernel leases and identity-owned sockets.
//!
//! Unix checks ownership and modes on every path and verifies peer credentials.
//! Windows checks each path's owner, protected access list and integrity label,
//! and verifies the peer process's token user.

use crate::{
    Error, Result,
    net::{Listener, Stream},
};
use std::{
    fs::{self, File, OpenOptions},
    io,
    path::{Component, Path, PathBuf},
    time::{Duration, Instant},
};

/// Where a default per-user root comes from.
#[derive(Debug, Clone, Copy)]
pub enum Home {
    Account,
    Environment,
}

/// Resolved root and fixed ordinary/control endpoint names. Resolution does no writes.
#[derive(Debug, Clone)]
pub struct Root {
    path: PathBuf,
}

/// Opaque native directory identity for product-owned durable scope binding.
/// A copied or recreated directory has a different identity even at the same
/// path. This is evidence to compare under exclusion, not an authority token.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RootIdentity {
    platform: String,
    volume: u64,
    object: String,
}

impl Root {
    /// Resolve a default root beneath the account home, or explicitly opt into `HOME`.
    ///
    /// # Errors
    /// Returns identity lookup, missing-home, invalid relative path or
    /// path-length errors.
    pub fn for_user(relative: &Path, home: Home) -> Result<Self> {
        if relative.as_os_str().is_empty()
            || relative
                .components()
                .any(|c| !matches!(c, Component::Normal(_)))
        {
            return Err(Error::PrivatePath);
        }
        Self::explicit(home_dir(home)?.join(relative))
    }

    /// Select an independent explicit root. Relative paths become absolute.
    ///
    /// # Errors
    /// Returns I/O or path-length errors. Parent components and symlinks are
    /// refused, as are Windows roots that are not on a local drive letter.
    pub fn explicit(path: impl AsRef<Path>) -> Result<Self> {
        let root = Self::resolve(path)?;
        if root
            .path
            .join("manager.sock")
            .as_os_str()
            .as_encoded_bytes()
            .len()
            >= SOCKET_PATH_LIMIT
        {
            return Err(Error::PathTooLong);
        }
        Ok(root)
    }

    pub(crate) fn resolve(path: impl AsRef<Path>) -> Result<Self> {
        let path = std::path::absolute(path)?;
        if path.components().any(|c| matches!(c, Component::ParentDir)) || !local_prefix(&path) {
            return Err(Error::PrivatePath);
        }
        // Resolve existing parent aliases such as the system's /tmp alias, but
        // leave the root itself for no-symlink validation during prepare.
        let mut resolved = path.clone();
        if let Some(parent) = path.parent() {
            for ancestor in parent.ancestors() {
                match fs::canonicalize(ancestor) {
                    Ok(base) => {
                        resolved = base.join(
                            path.strip_prefix(ancestor)
                                .map_err(|_| Error::PrivatePath)?,
                        );
                        break;
                    }
                    Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                    Err(e) => return Err(e.into()),
                }
            }
        }
        let path = simplify(resolved);
        // Resolution turns mapped network drives into UNC paths, so check again;
        // prepare and every privacy check also inspect the opened volume.
        if !local_prefix(&path) {
            return Err(Error::PrivatePath);
        }
        Ok(Self { path })
    }
    /// Root path, without creating it.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Read the current private directory's native identity without creating it.
    /// # Errors
    /// Returns native privacy, missing-path or metadata errors.
    pub fn identity(&self) -> Result<RootIdentity> {
        let identity = private(self.path(), false)?;
        Ok(RootIdentity {
            platform: std::env::consts::OS.into(),
            volume: identity.0,
            object: format!("{:x}", identity.1),
        })
    }
    /// Ordinary or reserved control socket path.
    #[must_use]
    pub fn socket(&self, control: bool) -> PathBuf {
        self.path.join(if control {
            "control.sock"
        } else {
            "manager.sock"
        })
    }

    /// Create a new private root beneath its resolved, existing parent.
    ///
    /// # Errors
    /// Returns I/O or privacy errors. An existing root is preserved. If creation
    /// succeeds but identity validation fails, the new directory may remain.
    pub fn create(&self) -> Result<RootIdentity> {
        create_private_dir(self.path())?;
        self.identity()
    }

    /// Create missing directories with 0700 and validate the final private root.
    ///
    /// # Errors
    /// Returns I/O or `PrivatePath` for symlinks, foreign or permissive roots.
    pub fn prepare(&self) -> Result<()> {
        let mut path = PathBuf::new();
        for component in self.path.components() {
            path.push(component);
            match fs::symlink_metadata(&path) {
                Ok(meta) if meta.is_dir() => {}
                Ok(_) => return Err(Error::PrivatePath),
                Err(error) if error.kind() == io::ErrorKind::NotFound => {
                    match create_private_dir(&path) {
                        Ok(()) => {}
                        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
                        Err(e) => return Err(e.into()),
                    }
                    private(&path, false)?;
                }
                Err(error) => return Err(error.into()),
            }
        }
        private(&self.path, false)?;
        Ok(())
    }

    /// Inspect without creating a directory or lock file.
    ///
    /// The probe locks only the liveness anchor on a root this release created
    /// or has owned, so it cannot make a concurrent [`Lease::acquire`] return
    /// `AlreadyRunning`. A root whose exclusion anchor predates this release is
    /// probed through that anchor until an owner from this release takes it
    /// over, to detect its older owner; there the probe can briefly contend
    /// with acquisition. Probes from an earlier release always lock
    /// `manager.lock`.
    ///
    /// # Errors
    /// Returns validation or I/O errors. The result is advisory because probes
    /// can observe each other and owners take the two locks in separate steps.
    pub fn leased(&self) -> Result<bool> {
        self.probe(open_existing(&self.path.join(LIVENESS_ANCHOR))?)
    }

    /// Probe after the first look for the liveness anchor found `liveness`.
    fn probe(&self, liveness: Option<File>) -> Result<bool> {
        let file = if let Some(file) = liveness {
            file
        } else {
            let Some(exclusion) = open_existing(&self.path.join(EXCLUSION_ANCHOR))? else {
                return Ok(false);
            };
            // Acquirers create the liveness anchor before any exclusion anchor
            // they create, so if this release created the exclusion anchor
            // just opened, the liveness anchor exists now. Without this second
            // look, a probe on a fresh root can lock exclusion under a
            // zero-wait acquirer and make it fail.
            open_existing(&self.path.join(LIVENESS_ANCHOR))?.unwrap_or(exclusion)
        };
        private_file(&file)?;
        match file.try_lock() {
            Ok(()) => Ok(false),
            Err(std::fs::TryLockError::WouldBlock) => Ok(true),
            Err(std::fs::TryLockError::Error(error)) => Err(error.into()),
        }
    }
}

#[cfg(target_os = "linux")]
pub(crate) const SOCKET_PATH_LIMIT: usize = 108;
#[cfg(windows)]
pub(crate) const SOCKET_PATH_LIMIT: usize = 108;
#[cfg(all(unix, not(target_os = "linux")))]
pub(crate) const SOCKET_PATH_LIMIT: usize = 104;

/// Windows roots must name a local drive letter: UNC, device and verbatim
/// forms are refused before they are opened. Unix paths have no prefix.
fn local_prefix(path: &Path) -> bool {
    match path.components().next() {
        Some(Component::Prefix(prefix)) => matches!(prefix.kind(), std::path::Prefix::Disk(_)),
        _ => cfg!(unix),
    }
}

/// Strip Windows' verbatim prefix from canonical paths: `AF_UNIX` addresses
/// cannot use it. Other platforms keep the path unchanged.
fn simplify(path: PathBuf) -> PathBuf {
    #[cfg(windows)]
    {
        if let Some(text) = path.to_str()
            && let Some(rest) = text.strip_prefix(r"\\?\")
            && !rest.starts_with("UNC\\")
        {
            return PathBuf::from(rest);
        }
    }
    path
}

#[cfg(unix)]
fn home_dir(home: Home) -> Result<PathBuf> {
    match home {
        Home::Account => Ok(nix::unistd::User::from_uid(nix::unistd::geteuid())?
            .ok_or(Error::PrivatePath)?
            .dir),
        Home::Environment => std::env::var_os("HOME")
            .map(PathBuf::from)
            .ok_or(Error::PrivatePath),
    }
}

#[cfg(windows)]
fn home_dir(home: Home) -> Result<PathBuf> {
    match home {
        Home::Account => Ok(crate::windows::profile_directory()?),
        Home::Environment => ["HOME", "USERPROFILE"]
            .iter()
            .find_map(std::env::var_os)
            .map(PathBuf::from)
            .ok_or(Error::PrivatePath),
    }
}

/// What identifies a path across replacement: device and inode on Unix,
/// volume serial number and 128-bit file ID on Windows.
#[cfg(unix)]
pub(crate) type Identity = (u64, u64);
#[cfg(windows)]
pub(crate) type Identity = crate::windows::Identity;

#[cfg(unix)]
fn create_private_dir(path: &Path) -> io::Result<()> {
    use std::os::unix::fs::DirBuilderExt;
    fs::DirBuilder::new().mode(0o700).create(path)
}

#[cfg(windows)]
fn create_private_dir(path: &Path) -> io::Result<()> {
    crate::windows::create_private_directory(path)
}

/// The anchor whose kernel lock excludes every other owner of a root.
const EXCLUSION_ANCHOR: &str = "manager.lock";
/// The anchor an owner locks shared after winning exclusion. Probes lock it
/// exclusively, so they detect owners without contending for exclusion.
const LIVENESS_ANCHOR: &str = "liveness.lock";

/// Open an existing anchor without creating it or following a link.
pub(crate) fn open_existing(path: &Path) -> Result<Option<File>> {
    match no_follow().read(true).write(true).open(path) {
        Ok(file) => Ok(Some(file)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}

fn no_follow() -> OpenOptions {
    let mut options = OpenOptions::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(nix::libc::O_NOFOLLOW);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.custom_flags(windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT);
    }
    options
}

#[cfg(unix)]
pub(crate) fn open_anchor(path: &Path) -> io::Result<File> {
    use std::os::unix::fs::OpenOptionsExt;
    no_follow()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .open(path)
}

#[cfg(windows)]
pub(crate) fn open_anchor(path: &Path) -> io::Result<File> {
    crate::windows::open_anchor(path)
}

#[cfg(unix)]
fn private(path: &Path, socket: bool) -> Result<Identity> {
    use std::os::unix::fs::{FileTypeExt, MetadataExt};
    let meta = fs::symlink_metadata(path)?;
    if meta.uid() != nix::unistd::geteuid().as_raw()
        || meta.mode() & 0o077 != 0
        || if socket {
            !meta.file_type().is_socket()
        } else {
            !meta.is_dir()
        }
    {
        return Err(Error::PrivatePath);
    }
    Ok((meta.dev(), meta.ino()))
}

#[cfg(windows)]
fn private(path: &Path, socket: bool) -> Result<Identity> {
    use crate::windows::Kind;
    let kind = if socket {
        Kind::Socket
    } else {
        Kind::Directory
    };
    crate::windows::private(path, kind)?.ok_or(Error::PrivatePath)
}

#[cfg(unix)]
pub(crate) fn private_file(file: &File) -> Result<()> {
    use std::os::unix::fs::MetadataExt;
    let meta = file.metadata()?;
    if !meta.is_file()
        || meta.uid() != nix::unistd::geteuid().as_raw()
        || meta.mode() & 0o077 != 0
        || meta.nlink() != 1
    {
        return Err(Error::PrivatePath);
    }
    Ok(())
}

#[cfg(windows)]
pub(crate) fn private_file(file: &File) -> Result<()> {
    if crate::windows::private_file(file, true)? {
        Ok(())
    } else {
        Err(Error::PrivatePath)
    }
}

#[cfg(unix)]
pub(crate) fn file_identity(file: &File) -> io::Result<Identity> {
    use std::os::unix::fs::MetadataExt;
    file.metadata().map(|meta| (meta.dev(), meta.ino()))
}

#[cfg(windows)]
pub(crate) fn file_identity(file: &File) -> io::Result<Identity> {
    crate::windows::file_identity(file)
}

#[cfg(unix)]
pub(crate) fn path_identity(path: &Path) -> io::Result<Identity> {
    use std::os::unix::fs::MetadataExt;
    fs::symlink_metadata(path).map(|meta| (meta.dev(), meta.ino()))
}

#[cfg(windows)]
pub(crate) fn path_identity(path: &Path) -> io::Result<Identity> {
    crate::windows::path_identity(path)
}

/// The identity of a socket this user owns at `path`, or `None` for any other
/// file. Windows sockets carry the creator's default owner until restricted,
/// so there the private root, validated first, establishes ownership.
#[cfg(unix)]
fn owned_socket(path: &Path) -> io::Result<Option<Identity>> {
    use std::os::unix::fs::{FileTypeExt, MetadataExt};
    let meta = fs::symlink_metadata(path)?;
    Ok(
        (meta.file_type().is_socket() && meta.uid() == nix::unistd::geteuid().as_raw())
            .then_some((meta.dev(), meta.ino())),
    )
}

#[cfg(windows)]
fn owned_socket(path: &Path) -> io::Result<Option<Identity>> {
    crate::windows::socket_identity(path)
}

/// Remove a socket whose identity the caller has just checked.
#[cfg(unix)]
fn remove_socket(path: &Path, _: Identity) -> io::Result<()> {
    fs::remove_file(path)
}

/// Remove a socket, rechecking its identity on the deleting handle. The name
/// disappears at once, so concurrent clients see it absent rather than denied.
#[cfg(windows)]
fn remove_socket(path: &Path, identity: Identity) -> io::Result<()> {
    crate::windows::remove_socket(path, identity)
}

/// Restrict a newly bound socket before publishing it.
#[cfg(unix)]
fn restrict_socket(path: &Path) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(0o600))
}

#[cfg(windows)]
fn restrict_socket(path: &Path) -> io::Result<()> {
    crate::windows::restrict_socket(path)
}

/// Bind a private nonblocking listener, replacing only an owned stale socket.
/// The caller holds the kernel lock that excludes every other binder of `path`.
pub(crate) fn bind_socket(path: &Path) -> Result<(Listener, Identity)> {
    match fs::symlink_metadata(path) {
        Ok(_) => {
            let identity = private(path, true)?;
            remove_socket(path, identity)?;
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(e.into()),
    }
    let listener = Listener::bind(path)?;
    restrict_socket(path)?;
    let identity = private(path, true)?;
    listener.set_nonblocking(true)?;
    Ok((listener, identity))
}

/// Remove the socket `bind_socket` published, preserving any replacement.
pub(crate) fn unlink_socket(path: &Path, bound: Identity) -> Result<()> {
    match owned_socket(path) {
        Ok(Some(identity)) if identity == bound => remove_socket(path, identity)?,
        Ok(_) => {}
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(e.into()),
    }
    Ok(())
}

/// Check a kernel-reported UID, also usable by platform adapters and forged-peer tests.
///
/// # Errors
/// Returns `Peer` unless the IDs are equal.
pub fn check_uid(peer: u32, owner: u32) -> Result<()> {
    if peer == owner {
        Ok(())
    } else {
        Err(Error::Peer)
    }
}

/// Verify every accepted or connected stream before reading a frame.
///
/// # Errors
/// Returns `Peer` or the credential system-call error.
#[cfg(unix)]
pub fn check_peer(stream: &Stream) -> Result<()> {
    #[cfg(target_os = "linux")]
    let uid =
        nix::sys::socket::getsockopt(stream, nix::sys::socket::sockopt::PeerCredentials)?.uid();
    #[cfg(not(target_os = "linux"))]
    let uid = nix::unistd::getpeereid(stream)?.0.as_raw();
    check_uid(uid, nix::unistd::geteuid().as_raw())
}

/// Verify every accepted or connected stream before reading a frame, by the
/// peer process's token user.
///
/// # Errors
/// Returns `Peer` when the peer process belongs to another user or cannot be
/// queried, or the socket error.
#[cfg(windows)]
pub fn check_peer(stream: &Stream) -> Result<()> {
    if crate::windows::peer_is_user(stream)? {
        Ok(())
    } else {
        Err(Error::Peer)
    }
}

/// Prepare a native private directory without imposing an IPC socket-path limit.
/// The same owner, ACL, local-volume and no-symlink checks as [`Root::prepare`]
/// apply. This does not create an endpoint or grant a process lease.
/// # Errors
/// Returns invalid paths, ownership/privacy failures or filesystem errors.
pub fn prepare_directory(path: impl AsRef<Path>) -> Result<PathBuf> {
    let root = Root::resolve(path)?;
    root.prepare()?;
    Ok(root.path)
}

/// Check an existing Windows private directory without creating it.
/// # Errors
/// Returns native validation or filesystem errors, including a missing directory.
#[cfg(windows)]
pub fn check_private_directory(path: &Path) -> Result<()> {
    private_directory_identity(path).map(drop)
}

/// Resolve and check a Windows directory and return its local path and file ID.
/// The volume and object IDs describe the directory itself, including when an
/// alternate spelling names the same directory.
/// # Errors
/// Returns native validation or filesystem errors, including a missing directory.
#[cfg(windows)]
pub fn private_directory_identity(path: &Path) -> Result<(PathBuf, u64, u128)> {
    let root = Root::resolve(path)?;
    let (volume, object) = private(root.path(), false)?;
    Ok((root.path, volume, object))
}

/// Check the opened Windows file in a previously checked private directory.
/// The owner-only access entries may be inherited from the directory.
/// # Errors
/// Returns native validation or filesystem errors, including permissive ACL entries,
/// multiple links, reparse points and nonlocal volume identities.
#[cfg(windows)]
pub fn check_private_child_file(file: &File) -> Result<()> {
    if crate::windows::private_file(file, false)? {
        Ok(())
    } else {
        Err(Error::PrivatePath)
    }
}

/// Check a user-owned local installation entry. Its inherited access rules
/// may grant access to the user, SYSTEM and Administrators.
///
/// This does not create files or establish a private IPC root. Validate each
/// relevant directory and file in the selected installation path.
///
/// # Errors
/// Refuses redirected, foreign-owned, nonlocal and other-user-accessible paths.
#[cfg(windows)]
pub fn check_user_installation(path: &Path) -> Result<()> {
    if crate::windows::user_installation(path)? {
        Ok(())
    } else {
        Err(Error::PrivatePath)
    }
}

/// Open a user-owned installation file and validate the same handle that
/// supplies its bytes.
///
/// # Errors
/// Refuses redirected, nonregular, foreign-owned, nonlocal and
/// other-user-accessible files. SYSTEM and Administrators may have access.
#[cfg(windows)]
pub fn open_user_installation_file(path: &Path) -> Result<File> {
    crate::windows::open_user_installation_file(path)
}

/// Exclusively lock a user-private Windows file without a socket-path limit.
/// The caller holds the returned handle for the lifetime of the lock.
/// # Errors
/// Returns `AlreadyRunning` on contention or a native validation or I/O error.
#[cfg(windows)]
pub fn lock_private_file(path: &Path) -> Result<File> {
    let directory = Root::resolve(path.parent().ok_or(Error::PrivatePath)?)?;
    let name = path.file_name().ok_or(Error::PrivatePath)?;
    directory.prepare()?;
    let file = open_anchor(&directory.path().join(name))?;
    private_file(&file)?;
    match file.try_lock() {
        Ok(()) => Ok(file),
        Err(std::fs::TryLockError::WouldBlock) => Err(Error::AlreadyRunning),
        Err(std::fs::TryLockError::Error(error)) => Err(error.into()),
    }
}

/// Resolve parent aliases and native local-path spelling without creating files
/// or imposing a socket-length limit. This does not establish ownership/privacy.
/// # Errors
/// Refuses parent traversal, unsupported volume roots or resolution errors.
pub fn local_path(path: impl AsRef<Path>) -> Result<PathBuf> {
    Ok(Root::resolve(simplify(path.as_ref().to_path_buf()))?.path)
}

/// Obtain the kernel-reported process ID after checking the peer's user.
/// Bind it to an already retained native child/process handle; a PID alone is
/// not a process incarnation or executable-authentication proof.
/// # Errors
/// Returns credential/query errors or `Unsupported` on other native platforms.
pub fn peer_pid(stream: &Stream) -> Result<u32> {
    check_peer(stream)?;
    #[cfg(target_os = "macos")]
    let pid = nix::sys::socket::getsockopt(stream, nix::sys::socket::sockopt::LocalPeerPid)?;
    #[cfg(target_os = "linux")]
    let pid =
        nix::sys::socket::getsockopt(stream, nix::sys::socket::sockopt::PeerCredentials)?.pid();
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    return u32::try_from(pid).map_err(|_| Error::Peer);
    #[cfg(windows)]
    return Ok(crate::windows::peer_pid(stream)?);
    #[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
    Err(Error::Unsupported)
}

/// Kernel-owned exclusive lock. The anchors are never unlinked or rewritten.
pub struct Lease {
    pub(crate) root: Root,
    // Drop closes the liveness file before the exclusion file.
    liveness: File,
    exclusion: File,
    identity: Identity,
    bound: [std::sync::atomic::AtomicBool; 2],
}
impl Lease {
    /// Wait with capped exponential backoff for an exiting owner.
    ///
    /// After winning exclusion, acquisition takes a shared lock on the
    /// liveness anchor. A wait for an in-flight [`Root::leased`] probe to
    /// release that anchor is outside the `wait` budget.
    ///
    /// # Errors
    /// Returns `AlreadyRunning` at the deadline; validation and I/O errors remain distinct.
    pub fn acquire(root: &Root, wait: Duration) -> Result<Self> {
        root.prepare()?;
        let liveness_path = root.path.join(LIVENESS_ANCHOR);
        let exclusion_path = root.path.join(EXCLUSION_ANCHOR);
        // Every exclusion anchor this release creates must follow a liveness
        // anchor, so that `Root::probe` never locks exclusion on such a root.
        // On a root whose exclusion anchor already exists, a missing liveness
        // anchor is created only after winning exclusion: a losing acquirer
        // must not hide an earlier release's owner, which only the exclusion
        // anchor shows to probes.
        let early = match open_existing(&exclusion_path)? {
            Some(_) => None,
            None => Some(open_anchor(&liveness_path)?),
        };
        let exclusion = open_anchor(&exclusion_path)?;
        private_file(&exclusion)?;
        let identity = private(root.path(), false)?;
        let deadline = Instant::now() + wait;
        let mut delay = Duration::from_millis(2);
        loop {
            match exclusion.try_lock() {
                Ok(()) => break,
                Err(std::fs::TryLockError::WouldBlock) if Instant::now() < deadline => {
                    std::thread::sleep(
                        delay.min(deadline.saturating_duration_since(Instant::now())),
                    );
                    delay = (delay * 2).min(Duration::from_millis(100));
                }
                Err(std::fs::TryLockError::WouldBlock) => return Err(Error::AlreadyRunning),
                Err(std::fs::TryLockError::Error(error)) => return Err(error.into()),
            }
        }
        let liveness = match early {
            Some(file) => file,
            None => open_anchor(&liveness_path)?,
        };
        private_file(&liveness)?;
        // A stale owner of a replaced exclusion anchor can still hold its
        // shared liveness lock. Only an exclusive probe can block this step.
        liveness.lock_shared()?;
        Ok(Self {
            root: root.clone(),
            liveness,
            exclusion,
            identity,
            bound: [const { std::sync::atomic::AtomicBool::new(false) }; 2],
        })
    }
    /// Revalidate that the private directory and lock anchors still name this
    /// lease. Products with writers outside the endpoint loop use this before
    /// publishing state or fencing authority. This is a bounded check, not an
    /// atomic filesystem transaction with subsequent product writes.
    ///
    /// # Errors
    /// Returns `PrivatePath` after replacement, or native validation/I/O errors.
    pub fn verify(&self) -> Result<()> {
        let root = private(self.root.path(), false)?;
        let exclusion = path_identity(&self.root.path.join(EXCLUSION_ANCHOR))?;
        let liveness = path_identity(&self.root.path.join(LIVENESS_ANCHOR))?;
        if root != self.identity
            || exclusion != file_identity(&self.exclusion)?
            || liveness != file_identity(&self.liveness)?
        {
            return Err(Error::PrivatePath);
        }
        Ok(())
    }

    /// Bind only while this lease is alive. Replace an owned stale socket only.
    ///
    /// # Errors
    /// Returns validation, socket or I/O errors. Non-sockets are preserved.
    pub fn bind(&self, control: bool) -> Result<Endpoint<'_>> {
        let slot = &self.bound[usize::from(control)];
        if slot.swap(true, std::sync::atomic::Ordering::SeqCst) {
            return Err(Error::EndpointBound);
        }
        let result = self.bind_once(control);
        if result.is_err() {
            slot.store(false, std::sync::atomic::Ordering::SeqCst);
        }
        result
    }

    fn bind_once(&self, control: bool) -> Result<Endpoint<'_>> {
        self.verify()?;
        let path = self.root.socket(control);
        let (listener, identity) = bind_socket(&path)?;
        Ok(Endpoint {
            lease: self,
            listener,
            identity,
            path,
            control,
        })
    }
}

/// A listener borrowing its lease, so the socket cannot outlive kernel exclusion.
pub struct Endpoint<'a> {
    lease: &'a Lease,
    listener: Listener,
    path: PathBuf,
    identity: Identity,
    control: bool,
}
impl Endpoint<'_> {
    /// Access the nonblocking listener for an external runtime adapter.
    #[must_use]
    pub fn listener(&self) -> &Listener {
        &self.listener
    }
    /// The socket's pathname.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Check that this listener's original private socket is still reachable
    /// at its published path under the active root lease.
    ///
    /// # Errors
    /// Returns a lease, path identity or native validation error.
    pub fn verify(&self) -> Result<()> {
        self.lease.verify()?;
        if owned_socket(&self.path)? != Some(self.identity) {
            return Err(Error::PrivatePath);
        }
        Ok(())
    }
    /// Remove only the socket identity bound here, while the lease is still held.
    ///
    /// # Errors
    /// Returns root/lease replacement or I/O errors. Foreign replacements are preserved.
    pub fn unlink(&self) -> Result<()> {
        self.lease.verify()?;
        unlink_socket(&self.path, self.identity)
    }
}
impl Drop for Endpoint<'_> {
    fn drop(&mut self) {
        let _ = self.unlink();
        self.lease.bound[usize::from(self.control)]
            .store(false, std::sync::atomic::Ordering::SeqCst);
    }
}

/// Connect without creating any files, validating both pathname and kernel peer.
///
/// # Errors
/// Returns `Absent`, `Starting`, `Capacity`, private-path, credential or transport
/// errors. An ambiguous refused connection to a leased endpoint is `Starting`;
/// on macOS this includes a full backlog as well as a stale/closed listener.
pub fn connect(root: &Root, control: bool, timeout: Duration) -> Result<Stream> {
    let stream = connect_for_exchange(root, control, timeout)?;
    stream.set_read_timeout(Some(timeout))?;
    stream.set_write_timeout(Some(timeout))?;
    Ok(stream)
}

// Framed exchanges set their own timeouts and can read a buffered refusal
// even when the peer closes before socket timeout setup on macOS.
pub(crate) fn connect_for_exchange(
    root: &Root,
    control: bool,
    timeout: Duration,
) -> Result<Stream> {
    if timeout.is_zero() {
        return Err(io::Error::from(io::ErrorKind::InvalidInput).into());
    }
    let until = Instant::now() + timeout;
    match private_for_connect(root.path(), false, until) {
        Ok(_) => {}
        Err(Error::Io(e)) if e.kind() == io::ErrorKind::NotFound => return Err(Error::Absent),
        Err(e) => return Err(e),
    }
    match private_for_connect(&root.socket(control), true, until) {
        Ok(_) => {}
        Err(Error::PrivatePath) => {
            // bind publishes an owned socket before it is restricted. A live
            // lease proves startup may still be preparing that endpoint. Do not
            // connect until a later probe validates private permissions.
            if owned_socket_for_connect(&root.socket(control), until)?.is_some() && root.leased()? {
                return Err(Error::Starting);
            }
            return Err(Error::PrivatePath);
        }
        Err(Error::Io(e)) if e.kind() == io::ErrorKind::NotFound => {
            return Err(if root.leased()? {
                Error::Starting
            } else {
                Error::Absent
            });
        }
        Err(e) => return Err(e),
    }
    let remaining = until.saturating_duration_since(Instant::now());
    if remaining.is_zero() {
        return Err(Error::Capacity);
    }
    let stream = match connect_bounded(&root.socket(control), remaining) {
        Ok(stream) => stream,
        Err(e)
            if matches!(
                e.kind(),
                io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
            ) || queue_full(&e) =>
        {
            return Err(Error::Capacity);
        }
        Err(e)
            if matches!(
                e.kind(),
                io::ErrorKind::ConnectionRefused | io::ErrorKind::NotFound
            ) =>
        {
            return Err(if root.leased()? {
                Error::Starting
            } else {
                Error::Absent
            });
        }
        Err(e) => return Err(e.into()),
    };
    check_peer(&stream)?;
    Ok(stream)
}

/// Connect to a named private socket without creating files. This is for
/// product-owned guard and transfer channels, outside the fixed manager lanes.
/// It validates the parent, socket and actual same-user peer, and bounds connect.
/// Unlike [`connect`], it performs no manager-lease or readiness classification.
/// The returned stream has read/write timeouts set to the remaining budget.
/// After the handshake, clear both with `set_read_timeout(None)` and
/// `set_write_timeout(None)` before using blocking I/O to observe owner EOF.
///
/// # Errors
/// Returns invalid options, private-path, path-length, peer or I/O failures.
pub fn connect_local(path: &Path, timeout: Duration) -> Result<Stream> {
    let until = Instant::now()
        .checked_add(timeout)
        .filter(|_| !timeout.is_zero())
        .ok_or(Error::Options)?;
    if !path.is_absolute() {
        return Err(Error::PrivatePath);
    }
    let parent = Root::explicit(path.parent().ok_or(Error::PrivatePath)?)?;
    let path = parent
        .path()
        .join(path.file_name().ok_or(Error::PrivatePath)?);
    private_for_connect(parent.path(), false, until)?;
    private_for_connect(&path, true, until)?;
    let remaining = until
        .checked_duration_since(Instant::now())
        .filter(|d| !d.is_zero())
        .ok_or(Error::Capacity)?;
    let stream = connect_bounded(&path, remaining)?;
    check_peer(&stream)?;
    let remaining = until
        .checked_duration_since(Instant::now())
        .filter(|d| !d.is_zero())
        .ok_or(Error::Capacity)?;
    stream.set_read_timeout(Some(remaining))?;
    stream.set_write_timeout(Some(remaining))?;
    Ok(stream)
}

fn private_for_connect(path: &Path, socket: bool, until: Instant) -> Result<Identity> {
    #[cfg(windows)]
    {
        use crate::windows::Kind;
        let kind = if socket {
            Kind::Socket
        } else {
            Kind::Directory
        };
        crate::windows::private_until(path, kind, until)?.ok_or(Error::PrivatePath)
    }
    #[cfg(unix)]
    {
        let _ = until;
        private(path, socket)
    }
}

#[cfg(test)]
#[test]
fn exclusive_root_and_bound_socket_report_original_identity() {
    let temporary = tempfile::tempdir().unwrap();
    let root = Root::explicit(temporary.path().join("acme")).unwrap();
    let identity = root.create().unwrap();
    assert!(root.create().is_err());
    assert_eq!(root.identity().unwrap(), identity);
    let lease = Lease::acquire(&root, Duration::ZERO).unwrap();
    let endpoint = lease.bind(false).unwrap();
    endpoint.verify().unwrap();
    endpoint.unlink().unwrap();
    assert!(endpoint.verify().is_err());
}

#[cfg(test)]
mod lease_tests {
    //! Liveness probes against real kernel locks on the root's anchors.

    use super::*;
    use std::sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
        mpsc,
    };

    fn prepared() -> (tempfile::TempDir, Root) {
        // macOS's per-user temporary directory is too long for socket paths.
        #[cfg(unix)]
        let temporary = tempfile::Builder::new()
            .prefix("acme-")
            .tempdir_in("/tmp")
            .unwrap();
        #[cfg(windows)]
        let temporary = tempfile::tempdir().unwrap();
        let root = Root::explicit(temporary.path().join("acme")).unwrap();
        root.prepare().unwrap();
        (temporary, root)
    }

    #[test]
    fn liveness_probes_never_make_a_zero_wait_acquire_fail() {
        const ROUNDS: usize = 500;
        let (temporary, _) = prepared();
        // Every round uses a fresh root, whose first acquisition creates both
        // anchors while probes watch it, then reacquires the used root.
        let roots: Arc<Vec<Root>> = Arc::new(
            (0..ROUNDS)
                .map(|round| {
                    let root = Root::explicit(temporary.path().join(round.to_string())).unwrap();
                    root.prepare().unwrap();
                    root
                })
                .collect(),
        );
        let current = Arc::new(AtomicUsize::new(0));
        let stop = Arc::new(AtomicBool::new(false));
        let probes: Vec<_> = (0..2)
            .map(|_| {
                let (roots, current, stop) =
                    (Arc::clone(&roots), Arc::clone(&current), Arc::clone(&stop));
                std::thread::spawn(move || {
                    let mut count = 0_u64;
                    while !stop.load(Ordering::Relaxed) {
                        roots[current.load(Ordering::Relaxed)].leased().unwrap();
                        count += 1;
                    }
                    count
                })
            })
            .collect();
        let acquired = (0..ROUNDS)
            .flat_map(|round| {
                current.store(round, Ordering::Relaxed);
                [(); 2].map(|()| Lease::acquire(&roots[round], Duration::ZERO).map(drop))
            })
            .flatten()
            .count();
        stop.store(true, Ordering::Relaxed);
        for probe in probes {
            assert!(probe.join().unwrap() > 0);
        }
        assert_eq!(acquired, 2 * ROUNDS);
    }

    #[test]
    fn a_probe_that_missed_a_new_liveness_anchor_never_locks_exclusion() {
        let (_temporary, root) = prepared();
        // The probe looked before an acquirer created the liveness anchor;
        // the acquirer now holds exclusion and has not locked liveness yet.
        let liveness = open_anchor(&root.path().join(LIVENESS_ANCHOR)).unwrap();
        let exclusion = open_anchor(&root.path().join(EXCLUSION_ANCHOR)).unwrap();
        exclusion.lock().unwrap();
        assert!(!root.probe(None).unwrap());
        liveness.lock_shared().unwrap();
        assert!(root.probe(None).unwrap());
    }

    #[test]
    fn an_in_flight_probe_delays_but_never_refuses_acquisition() {
        let (_temporary, root) = prepared();
        let probe = open_anchor(&root.path().join(LIVENESS_ANCHOR)).unwrap();
        probe.lock().unwrap();
        let (sender, receiver) = mpsc::channel();
        let acquiring = root.clone();
        let acquirer = std::thread::spawn(move || {
            sender
                .send(Lease::acquire(&acquiring, Duration::ZERO))
                .unwrap();
        });
        assert!(matches!(
            receiver.recv_timeout(Duration::from_millis(100)),
            Err(mpsc::RecvTimeoutError::Timeout)
        ));
        drop(probe);
        let lease = receiver
            .recv_timeout(Duration::from_secs(10))
            .unwrap()
            .unwrap();
        acquirer.join().unwrap();
        assert!(root.leased().unwrap());
        lease.verify().unwrap();
        drop(lease);
        assert!(!root.leased().unwrap());
    }

    #[test]
    fn a_root_without_a_liveness_anchor_is_probed_through_exclusion() {
        let (_temporary, root) = prepared();
        assert!(!root.leased().unwrap());
        let owner = open_anchor(&root.path().join(EXCLUSION_ANCHOR)).unwrap();
        owner.lock().unwrap();
        assert!(root.leased().unwrap());
        assert!(!root.path().join(LIVENESS_ANCHOR).exists());
        drop(owner);
        assert!(!root.leased().unwrap());
    }

    #[test]
    fn a_failed_acquisition_keeps_an_earlier_release_owner_visible() {
        let (_temporary, root) = prepared();
        // An earlier release's owner locks only the exclusion anchor.
        let owner = open_anchor(&root.path().join(EXCLUSION_ANCHOR)).unwrap();
        owner.lock().unwrap();
        assert!(matches!(
            Lease::acquire(&root, Duration::ZERO),
            Err(Error::AlreadyRunning)
        ));
        assert!(root.leased().unwrap());
        drop(owner);
        let lease = Lease::acquire(&root, Duration::ZERO).unwrap();
        assert!(root.leased().unwrap());
        lease.verify().unwrap();
    }

    #[test]
    fn writer_revalidation_refuses_a_replaced_liveness_anchor() {
        let (_temporary, root) = prepared();
        let lease = Lease::acquire(&root, Duration::ZERO).unwrap();
        fs::rename(
            root.path().join(LIVENESS_ANCHOR),
            root.path().join("retired.lock"),
        )
        .unwrap();
        drop(open_anchor(&root.path().join(LIVENESS_ANCHOR)).unwrap());
        assert!(matches!(lease.verify(), Err(Error::PrivatePath)));
    }
}

#[cfg(all(test, unix))]
mod named_local_tests {
    use super::*;
    use std::io::{Read, Write};
    use std::os::unix::fs::PermissionsExt;
    #[test]
    fn named_local_deadline_exchange_can_be_reset_for_blocking_owner_reads() {
        let temporary = tempfile::tempdir().unwrap();
        let root = Root::explicit(temporary.path().join("private")).unwrap();
        root.prepare().unwrap();
        let path = root.path().join("guard.sock");
        let listener = crate::net::Listener::bind(&path).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        let mut client = connect_local(&path, Duration::from_secs(1)).unwrap();
        assert!(client.read_timeout().unwrap().is_some());
        assert!(client.write_timeout().unwrap().is_some());
        let mut peer = listener.accept().unwrap().0;
        peer.write_all(&[1]).unwrap();
        {
            let mut wire =
                crate::frame::Deadline::new(&client, Instant::now() + Duration::from_secs(1));
            wire.read_exact(&mut [0]).unwrap();
            wire.write_all(&[2]).unwrap();
        }
        assert!(client.read_timeout().unwrap().is_some());
        assert!(client.write_timeout().unwrap().is_some());
        client.set_read_timeout(None).unwrap();
        client.set_write_timeout(None).unwrap();
        assert_eq!(client.read_timeout().unwrap(), None);
        assert_eq!(client.write_timeout().unwrap(), None);
        peer.read_exact(&mut [0]).unwrap();
        peer.write_all(&[3]).unwrap();
        let mut byte = [0];
        client.read_exact(&mut byte).unwrap();
        assert_eq!(byte, [3]);
        drop(peer);
        assert_eq!(client.read(&mut byte).unwrap(), 0);
    }

    #[test]
    fn named_local_connections_validate_privacy_peer_and_options_without_starting_anything() {
        let temporary = tempfile::tempdir().unwrap();
        let root = Root::explicit(temporary.path().join("private")).unwrap();
        assert!(connect_local(&root.path().join("guard.sock"), Duration::from_millis(50)).is_err());
        assert!(!root.path().exists());
        root.prepare().unwrap();
        let path = root.path().join("guard.sock");
        let listener = crate::net::Listener::bind(&path).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        let client = connect_local(&path, Duration::from_secs(1)).unwrap();
        let server = listener.accept().unwrap().0;
        check_peer(&client).unwrap();
        check_peer(&server).unwrap();
        assert!(matches!(
            connect_local(&path, Duration::ZERO),
            Err(Error::Options)
        ));
        assert!(matches!(
            connect_local(Path::new("guard.sock"), Duration::from_secs(1)),
            Err(Error::PrivatePath)
        ));
        fs::set_permissions(&path, fs::Permissions::from_mode(0o666)).unwrap();
        assert!(matches!(
            connect_local(&path, Duration::from_secs(1)),
            Err(Error::PrivatePath)
        ));
    }
}

fn owned_socket_for_connect(path: &Path, until: Instant) -> io::Result<Option<Identity>> {
    #[cfg(windows)]
    {
        crate::windows::socket_identity_until(path, until)
    }
    #[cfg(unix)]
    {
        let _ = until;
        owned_socket(path)
    }
}

#[cfg(windows)]
fn connect_bounded(path: &Path, timeout: Duration) -> io::Result<Stream> {
    crate::windows::connect(path, timeout)
}

#[cfg(windows)]
fn queue_full(error: &io::Error) -> bool {
    crate::windows::queue_full(error)
}

#[cfg(unix)]
fn queue_full(_: &io::Error) -> bool {
    false
}

#[cfg(unix)]
fn connect_bounded(path: &Path, timeout: Duration) -> io::Result<Stream> {
    use nix::{
        poll::{PollFd, PollFlags, poll},
        sys::socket::{
            AddressFamily, SockFlag, SockType, UnixAddr, connect, getsockopt, socket,
            sockopt::SocketError,
        },
    };
    use std::os::fd::{AsFd, AsRawFd};
    if timeout.is_zero() {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let deadline = Instant::now()
        .checked_add(timeout)
        .ok_or(io::ErrorKind::InvalidInput)?;
    let fd = socket(
        AddressFamily::Unix,
        SockType::Stream,
        SockFlag::empty(),
        None,
    )?;
    nix::fcntl::fcntl(
        &fd,
        nix::fcntl::FcntlArg::F_SETFD(nix::fcntl::FdFlag::FD_CLOEXEC),
    )?;
    nix::fcntl::fcntl(
        &fd,
        nix::fcntl::FcntlArg::F_SETFL(nix::fcntl::OFlag::O_NONBLOCK),
    )?;
    let address = UnixAddr::new(path)?;
    match connect(fd.as_raw_fd(), &address) {
        Ok(()) => {}
        Err(nix::errno::Errno::EINPROGRESS) => {
            let mut descriptors = [PollFd::new(fd.as_fd(), PollFlags::POLLOUT)];
            wait_for_connect(deadline, |timeout| poll(&mut descriptors, timeout))?;
            let error = getsockopt(&fd, SocketError)?;
            if error != 0 {
                return Err(io::Error::from_raw_os_error(error));
            }
        }
        Err(e) => return Err(e.into()),
    }
    let stream = Stream::from(fd);
    stream.set_nonblocking(false)?;
    Ok(stream)
}

#[cfg(unix)]
fn wait_for_connect(
    deadline: Instant,
    mut wait: impl FnMut(nix::poll::PollTimeout) -> nix::Result<i32>,
) -> io::Result<()> {
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(io::ErrorKind::TimedOut.into());
        }
        let millis = i32::try_from(remaining.as_nanos().div_ceil(1_000_000)).unwrap_or(i32::MAX);
        let timeout =
            nix::poll::PollTimeout::try_from(millis).unwrap_or(nix::poll::PollTimeout::MAX);
        match wait(timeout) {
            Ok(0) | Err(nix::errno::Errno::EINTR) => {}
            Ok(_) => return Ok(()),
            Err(error) => return Err(error.into()),
        }
    }
}

#[cfg(all(test, windows))]
mod windows_roots {
    //! Root resolution on a Windows host.

    use super::*;

    #[test]
    fn network_roots_are_refused_and_local_roots_prepare_privately() {
        assert!(matches!(
            Root::explicit(r"\\localhost\C$\Acme\runtime"),
            Err(Error::PrivatePath)
        ));
        let temporary = tempfile::tempdir().unwrap();
        let root = Root::explicit(temporary.path().join("acme").join("runtime")).unwrap();
        root.prepare().unwrap();
        assert!(!root.leased().unwrap());
        assert_eq!(
            local_path(root.path().canonicalize().unwrap()).unwrap(),
            root.path()
        );
        let lease = Lease::acquire(&root, Duration::ZERO).unwrap();
        assert!(root.leased().unwrap());
        let endpoint = lease.bind(false).unwrap();
        let client = connect(&root, false, Duration::from_secs(2)).unwrap();
        check_peer(&client).unwrap();
        drop(client);
        endpoint.unlink().unwrap();
        assert!(!root.socket(false).exists());
    }

    #[test]
    #[ignore = "mapping the administrative share needs an elevated session"]
    fn a_mapped_network_drive_root_is_refused_without_changes() {
        struct Mapping(String);
        impl Drop for Mapping {
            fn drop(&mut self) {
                let _ = std::process::Command::new("net")
                    .args(["use", &self.0, "/delete", "/y"])
                    .stdout(std::process::Stdio::null())
                    .status();
            }
        }
        let temporary = tempfile::tempdir().unwrap();
        let relative = temporary.path().strip_prefix(r"C:\").unwrap();
        // A letter can be free yet keep a remembered mapping, which refuses `net use`.
        let drive = ('M'..='Z')
            .rev()
            .map(|letter| format!("{letter}:"))
            .filter(|drive| !Path::new(&format!(r"{drive}\")).exists())
            .find(|drive| {
                std::process::Command::new("net")
                    .args(["use", drive, r"\\localhost\C$", "/persistent:no"])
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null())
                    .status()
                    .unwrap()
                    .success()
            })
            .expect("no drive letter could map the administrative share");
        let _mapping = Mapping(drive.clone());
        let path = Path::new(&format!(r"{drive}\")).join(relative).join("acme");
        assert!(path.parent().unwrap().is_dir(), "{}", path.display());
        let refused = Root::explicit(&path).and_then(|root| root.prepare());
        assert!(matches!(refused, Err(Error::PrivatePath)), "{refused:?}");
        assert!(!temporary.path().join("acme").exists());
    }

    #[test]
    fn an_existing_inherited_root_is_refused_without_repair() {
        let temporary = tempfile::tempdir().unwrap();
        let path = temporary.path().join("ordinary");
        fs::create_dir(&path).unwrap();
        let root = Root::explicit(&path).unwrap();
        assert!(matches!(root.prepare(), Err(Error::PrivatePath)));
        assert!(matches!(
            Lease::acquire(&root, Duration::ZERO),
            Err(Error::PrivatePath)
        ));
        assert!(!path.join(EXCLUSION_ANCHOR).exists());
        assert!(!path.join(LIVENESS_ANCHOR).exists());
    }
}

#[cfg(all(test, unix))]
mod tests {
    //! Interrupted poll behavior using a real socket and an injected kernel result.

    use super::*;
    use nix::{
        errno::Errno,
        poll::{PollFd, PollFlags, poll},
    };
    use std::os::fd::AsFd;

    #[test]
    fn interrupted_connect_poll_retries_the_same_socket() {
        let (stream, _peer) = Stream::pair().unwrap();
        let mut descriptors = [PollFd::new(stream.as_fd(), PollFlags::POLLOUT)];
        let mut calls = 0;
        let result = wait_for_connect(Instant::now() + Duration::from_secs(1), |timeout| {
            calls += 1;
            if calls == 1 {
                Err(Errno::EINTR)
            } else {
                poll(&mut descriptors, timeout)
            }
        });
        assert!(result.is_ok(), "{result:?}");
        assert_eq!(calls, 2);
    }

    #[test]
    fn interruption_at_connect_deadline_does_not_renew_the_budget() {
        let (stream, _peer) = Stream::pair().unwrap();
        let mut descriptors = [PollFd::new(stream.as_fd(), PollFlags::POLLIN)];
        let mut calls = 0;
        let result = wait_for_connect(Instant::now() + Duration::from_millis(20), |timeout| {
            calls += 1;
            if calls == 1 {
                assert_eq!(poll(&mut descriptors, timeout)?, 0);
                Err(Errno::EINTR)
            } else {
                Ok(1)
            }
        });
        assert!(matches!(result, Err(error) if error.kind() == io::ErrorKind::TimedOut));
        assert_eq!(calls, 1);
    }
}
