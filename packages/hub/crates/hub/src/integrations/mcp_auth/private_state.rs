//! Bounded private control metadata. OAuth payloads never use this storage.
#[cfg(test)]
mod tests;
use super::home::Home;
use anyhow::{Result, ensure};
use serde::{Serialize, de::DeserializeOwned};
use std::{
    fs,
    io::{Read, Write},
    path::Path,
};

pub(super) const LIMIT: usize = 1024 * 1024;

pub(super) fn read<T: DeserializeOwned>(home: &Home, path: &Path) -> Result<T> {
    serde_json::from_slice(&read_bytes(home, path)?)
        .map_err(|_| anyhow::anyhow!("Invalid auth control metadata schema"))
}

/// The bounded bytes of a private, user-owned regular file, before any schema.
pub(super) fn read_bytes(home: &Home, path: &Path) -> Result<Vec<u8>> {
    home.private_dir(
        path.parent()
            .ok_or_else(|| anyhow::anyhow!("Missing private parent"))?,
    )?;
    let meta = fs::symlink_metadata(path)?;
    ensure!(
        meta.is_file() && !meta.file_type().is_symlink() && meta.len() <= LIMIT as u64,
        "Invalid private auth control metadata"
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        ensure!(
            meta.mode().trailing_zeros() >= 6 && meta.uid() == nix::unistd::geteuid().as_raw(),
            "Auth control metadata is not private"
        );
    }
    let mut options = fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(nix::libc::O_NOFOLLOW);
    }
    let mut bytes = Vec::new();
    options
        .open(path)?
        .take(LIMIT as u64 + 1)
        .read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() <= LIMIT,
        "Auth control metadata exceeds capacity"
    );
    Ok(bytes)
}

pub(super) fn write<T: Serialize>(home: &Home, path: &Path, value: &T) -> Result<()> {
    write_observed(home, path, value, |_| Ok(()))
}

pub(super) fn write_observed<T: Serialize>(
    home: &Home,
    path: &Path,
    value: &T,
    mut checkpoint: impl FnMut(&str) -> Result<()>,
) -> Result<()> {
    let parent = path
        .parent()
        .ok_or_else(|| anyhow::anyhow!("Missing private parent"))?;
    home.private_dir(parent)?;
    let bytes = serde_json::to_vec(value)?;
    ensure!(
        bytes.len() <= LIMIT,
        "Auth control metadata exceeds capacity"
    );
    let temporary = path.with_extension(format!(
        "{}.tmp",
        super::sessions::grants_token()
            .map_err(|_| anyhow::anyhow!("No metadata identity"))?
            .as_str()
    ));
    let result = (|| -> Result<()> {
        checkpoint("publication_opening")?;
        let mut options = fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600).custom_flags(nix::libc::O_NOFOLLOW);
        }
        let mut file = options.open(&temporary)?;
        checkpoint("publication_writing")?;
        file.write_all(&bytes)?;
        checkpoint("publication_file_syncing")?;
        crate::integrations::mcp_project::sync(&file)?;
        checkpoint("publication_file_synced")?;
        checkpoint("publication_renaming")?;
        fs::rename(&temporary, path)?;
        checkpoint("publication_renamed")?;
        checkpoint("publication_directory_syncing")?;
        crate::integrations::mcp_project::sync_directory(parent)?;
        checkpoint("publication_directory_synced")?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(temporary);
    }
    result
}
