//! Bounded installation receipts for product-owned executable image stores.

use super::wire;
use canonic_process_kit::version::Version;
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, File},
    io::{self, Read},
    path::{Path, PathBuf},
};

/// Maximum bytes in one installation receipt.
pub const RECEIPT_BYTES: usize = 16 * 1024;

/// The publication for one installed executable and its immutable image.
/// A parsed receipt only declares identity. The launcher still verifies and
/// pins the exact image and authenticates the process that became ready.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Image {
    pub format: u32,
    pub anchor: PathBuf,
    pub image: PathBuf,
    pub digest: String,
    pub build: String,
    pub resident: String,
    pub wire: u32,
}

/// Name of the receipt alongside the installed command.
#[must_use]
pub fn receipt_path(anchor: &Path) -> PathBuf {
    let mut name = anchor.as_os_str().to_owned();
    name.push(".mcp-update.json");
    PathBuf::from(name)
}

/// Whether this is a canonical lowercase SHA-256 digest.
#[must_use]
pub fn valid_digest(digest: &str) -> bool {
    digest.len() == 64
        && digest
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
}

/// Read the publication for an exact installation. `store` and `executable`
/// are product-controlled path components, never receipt fields.
/// # Errors
/// Refuses unreadable, nonregular and oversized receipts, unsupported wire
/// versions and image paths outside the selected installation layout.
pub fn read(anchor: &Path, store: &str, executable: &str) -> io::Result<Option<Image>> {
    let path = receipt_path(anchor);
    let metadata = match fs::symlink_metadata(&path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    check_metadata(&metadata)?;
    let file = open_receipt(&path)?;
    check_metadata(&file.metadata()?)?;
    let mut bytes = Vec::new();
    file.take((RECEIPT_BYTES + 1) as u64)
        .read_to_end(&mut bytes)?;
    let image: Image = wire::decode(&bytes, RECEIPT_BYTES)
        .map_err(|_| io::Error::other("invalid MCP installation receipt"))?;
    let expected = anchor
        .parent()
        .ok_or_else(|| io::Error::other("installation parent missing"))?
        .join(store)
        .join(&image.digest)
        .join(executable);
    if image.format != 1 || image.anchor != anchor || image.wire != wire::VERSION {
        return Err(io::Error::other("foreign MCP installation receipt"));
    }
    if !valid_digest(&image.digest) || image.image != expected {
        return Err(io::Error::other(
            "candidate lies outside pinned installation",
        ));
    }
    Version::parse(&image.build).map_err(io::Error::other)?;
    Ok(Some(image))
}

#[cfg(unix)]
fn open_receipt(path: &Path) -> io::Result<File> {
    use rustix::fs::{Mode, OFlags, open};

    // Do not follow a replacement symlink or block on a racing FIFO.
    Ok(File::from(open(
        path,
        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
        Mode::empty(),
    )?))
}

#[cfg(windows)]
fn open_receipt(path: &Path) -> io::Result<File> {
    File::open(path)
}

fn check_metadata(metadata: &fs::Metadata) -> io::Result<()> {
    if !metadata.is_file() || metadata.len() > RECEIPT_BYTES as u64 {
        return Err(io::Error::other("invalid MCP installation receipt"));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if metadata.uid() != rustix::process::geteuid().as_raw()
            || metadata.mode() & 0o022 != 0
            || metadata.nlink() != 1
        {
            return Err(io::Error::other("unsafe MCP installation receipt"));
        }
    }
    Ok(())
}
