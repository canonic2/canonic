//! Runtime filesystem observations shared by receipt owners and workspace storage.
use crate::{Error, Result};
use serde::{Deserialize, Serialize};
#[cfg(unix)]
use std::os::unix::fs::MetadataExt;
use std::path::Component;
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
};
#[cfg(target_os = "macos")]
mod volume;

#[must_use]
pub fn join_relative(project: &Path, relative: &Path) -> PathBuf {
    let mut path = project.to_owned();
    for part in relative.components() {
        match part {
            Component::ParentDir => {
                path.pop();
            }
            Component::Normal(name) => path.push(name),
            _ => {}
        }
    }
    path
}

/// A native filesystem identity. Directory identities are observed at runtime
/// to guard one operation against a concurrent swap; persisted records carry
/// none: state format 10 stores bindings as paths, and older records'
/// identities are cleared when their state is converted. An unset identity
/// constrains nothing. The one exception is a confirmed cleanup inventory,
/// whose entry identities persist from confirmation to effect and must both be
/// [`Identity::verifiable`] before they are matched.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Identity {
    pub device: u64,
    pub inode: u64,
    /// Persistent macOS volume identity.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub volume: Option<[u8; 16]>,
    /// When the file system created this inode, in nanoseconds since the Unix
    /// epoch, where it reports one. It tells a recreated entry apart from the
    /// original even when the file system hands it the same inode number.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub birth: Option<std::num::NonZeroU64>,
}

impl Identity {
    /// A reported creation time; zero, pre-epoch or unrepresentable values,
    /// which some file systems report for an unknown time, are unavailable.
    /// Only Unix hosts observe entry identities; elsewhere this would be dead
    /// code, which Hub's `warnings = "deny"` build rejects.
    #[cfg(unix)]
    pub fn birth_of(time: std::time::SystemTime) -> Option<std::num::NonZeroU64> {
        let since = time.duration_since(std::time::UNIX_EPOCH).ok()?;
        u64::try_from(since.as_nanos())
            .ok()
            .and_then(std::num::NonZeroU64::new)
    }

    #[must_use]
    pub fn is_unset(&self) -> bool {
        self.device == 0 && self.inode == 0 && self.volume.is_none() && self.birth.is_none()
    }

    /// Whether both observations name the same entry. An unset side,
    /// such as one read from persisted state, constrains nothing. Birth times
    /// are compared when both sides have one.
    #[must_use]
    pub fn matches(&self, other: &Self) -> bool {
        if self.is_unset() || other.is_unset() {
            return true;
        }
        self.inode == other.inode
            && match (self.volume, other.volume) {
                (Some(left), Some(right)) => left == right,
                (None, None) => self.device == other.device,
                _ => false,
            }
            && match (self.birth, other.birth) {
                (Some(left), Some(right)) => left == right,
                _ => true,
            }
    }

    /// Whether this identity can be persisted as evidence that a later
    /// observation is the same entry and not one created at a reused inode.
    /// A birth time is required on every host: a macOS volume UUID names the
    /// volume, not the entry, and volumes other than APFS (NFS, exFAT) can
    /// give a freed inode number to the next file. Without this requirement a
    /// recreated entry is deleted as the confirmed one (issue #76).
    #[must_use]
    pub fn verifiable(&self) -> bool {
        !self.is_unset() && self.birth.is_some()
    }
}

/// A directory named by its path. The identity is a runtime observation for
/// race guards; persisted bindings omit it (see [`Identity`]), so equality
/// compares paths only.
#[derive(Debug, Clone, Serialize, Deserialize, Eq)]
#[serde(deny_unknown_fields)]
pub struct Binding {
    pub path: PathBuf,
    #[serde(default, skip_serializing_if = "Identity::is_unset")]
    pub identity: Identity,
}

impl PartialEq for Binding {
    fn eq(&self, other: &Self) -> bool {
        self.path == other.path
    }
}

impl Binding {
    /// The same location; identity guards belong to the operation using it.
    #[must_use]
    pub fn same(&self, other: &Self) -> bool {
        self.path == other.path && self.identity.matches(&other.identity)
    }

    /// The path alone, as persisted state records it.
    pub fn stored(&mut self) {
        self.identity = Identity::default();
    }

    #[must_use]
    pub fn same_map(left: &BTreeMap<String, Self>, right: &BTreeMap<String, Self>) -> bool {
        left.len() == right.len()
            && left
                .iter()
                .all(|(key, binding)| right.get(key).is_some_and(|other| binding.same(other)))
    }
}

pub fn identity(path: &Path) -> Result<Identity> {
    let metadata =
        fs::symlink_metadata(path).map_err(|cause| Error::io("inspect", path, &cause))?;
    if !metadata.is_dir() || metadata.file_type().is_symlink() {
        return Err(Error::new(
            "path_identity",
            "expected a directory, not a symlink",
        ));
    }
    #[cfg(unix)]
    return Ok(Identity {
        device: metadata.dev(),
        inode: metadata.ino(),
        #[cfg(target_os = "macos")]
        volume: persistent_volume(path)?,
        #[cfg(not(target_os = "macos"))]
        volume: None,
        birth: None,
    });
    #[cfg(not(unix))]
    Err(Error::new(
        "unsupported_platform",
        "native directory identity is unavailable",
    ))
}

/// Native identity of any entry, including files and symlinks, without following it.
/// The birth time comes from the same observation as the inode: on Linux with
/// glibc, `symlink_metadata` is one `statx` call that requests `STATX_BTIME`,
/// and the time is present only when the file system reports it.
pub fn entry_identity(path: &Path) -> Result<(Identity, bool)> {
    let metadata =
        fs::symlink_metadata(path).map_err(|cause| Error::io("inspect", path, &cause))?;
    #[cfg(unix)]
    return Ok((
        Identity {
            device: metadata.dev(),
            inode: metadata.ino(),
            #[cfg(target_os = "macos")]
            volume: persistent_volume(path)?,
            #[cfg(not(target_os = "macos"))]
            volume: None,
            birth: metadata.created().ok().and_then(Identity::birth_of),
        },
        metadata.is_dir(),
    ));
    #[cfg(not(unix))]
    {
        let _ = metadata;
        Err(Error::new(
            "unsupported_platform",
            "native entry identity is unavailable",
        ))
    }
}

/// The volume UUID that identities record; only macOS reports one.
#[cfg(target_os = "macos")]
fn persistent_volume(path: &Path) -> Result<Option<[u8; 16]>> {
    volume::uuid(path).map(Some)
}

pub fn binding(path: &Path) -> Result<Binding> {
    let path = path
        .canonicalize()
        .map_err(|cause| Error::io("locate", path, &cause))?;
    let identity = identity(&path)?;
    Ok(Binding { path, identity })
}

pub fn verify(binding: &Binding) -> Result<()> {
    if !identity(&binding.path)?.matches(&binding.identity) {
        return Err(Error::new(
            "path_replaced",
            "directory identity changed; explicit reconciliation is required",
        ));
    }
    Ok(())
}

pub fn matches_identity(path: &Path, expected: Option<&Identity>) -> Result<bool> {
    let observed = identity(path)?;
    Ok(expected.is_some_and(|expected| observed.matches(expected)))
}
