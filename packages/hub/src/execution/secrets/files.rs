//! Durable ownership for explicitly materialized files in a checkout.

use super::{dotenv, open_regular, private_bytes};
use crate::interface::hash;
use crate::workspaces::{
    model::{Binding, Error, Result},
    storage,
};
use serde::{Deserialize, Serialize};
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
};
use tempfile::NamedTempFile;

const LIMIT: usize = 2 * 1024 * 1024;

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Receipt {
    checkout: Binding,
    path: String,
    digest: String,
    device: u64,
    inode: u64,
}

fn refused() -> Error {
    Error::new(
        "secret_file_destination",
        "secret file needs an ignored path in an existing, non-symlink checkout directory",
    )
}

fn conflict() -> Error {
    Error::new(
        "secret_file_conflict",
        "secret file destination already exists, changed, or belongs to another owner; preserve or move the existing file before retrying",
    )
}

#[cfg(unix)]
pub(super) fn vacant(checkout: &Binding, path: &str) -> Result<PathBuf> {
    let path = destination(checkout, path)?;
    match path.symlink_metadata() {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(path),
        _ => Err(conflict()),
    }
}

fn destination(checkout: &Binding, path: &str) -> Result<PathBuf> {
    if path.is_empty()
        || path.split('/').any(|part| {
            part.is_empty()
                || matches!(part, "." | ".." | ".git" | ".hub" | ".gate")
                || !part
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-' | b'_'))
        })
    {
        return Err(refused());
    }
    storage::verify(checkout).map_err(|_| refused())?;
    let destination = checkout.path.join(path);
    let parent = destination.parent().ok_or_else(refused)?;
    if parent.canonicalize().ok().as_deref() != Some(parent)
        || !dotenv::ignored(&checkout.path, path)
    {
        return Err(refused());
    }
    Ok(destination)
}

#[cfg(unix)]
fn identity(file: &fs::File) -> Result<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    let metadata = file.metadata()?;
    Ok((metadata.dev(), metadata.ino()))
}

#[cfg(not(unix))]
fn identity(_: &fs::File) -> Result<(u64, u64)> {
    Err(Error::new(
        "secret_file_platform",
        "checkout secret files require a supported Unix host",
    ))
}

fn observe(path: &Path) -> Result<Option<(u64, u64, String)>> {
    match fs::symlink_metadata(path) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Ok(metadata) if metadata.is_file() => {}
        _ => return Err(conflict()),
    }
    let file = open_regular(path).map_err(|_| conflict())?;
    let (device, inode) = identity(&file)?;
    let bytes = private_bytes(path, LIMIT).map_err(|_| conflict())?;
    Ok(Some((device, inode, hash::digest(&bytes))))
}

fn matches(receipt: &Receipt, (device, inode, digest): &(u64, u64, String)) -> bool {
    receipt.device == *device && receipt.inode == *inode && receipt.digest == *digest
}

fn prepare(
    checkout: &Binding,
    path: &str,
    scratch: &Path,
    bytes: &[u8],
) -> Result<(NamedTempFile, Receipt)> {
    if bytes.len() > LIMIT {
        return Err(Error::new(
            "secret_input_limit",
            "secret file exceeds the 2 MiB limit",
        ));
    }
    let mut temp = NamedTempFile::new_in(scratch)?;
    temp.write_all(bytes)?;
    storage::sync(temp.as_file())?;
    let (device, inode) = identity(temp.as_file())?;
    Ok((
        temp,
        Receipt {
            checkout: checkout.clone(),
            path: path.into(),
            digest: hash::digest(bytes),
            device,
            inode,
        },
    ))
}

#[cfg(unix)]
pub(super) fn launch(
    checkout: &Binding,
    path: &str,
    bytes: &[u8],
    record: &Path,
) -> Result<PathBuf> {
    let target = vacant(checkout, path)?;
    let (temp, receipt) = prepare(checkout, path, record.parent().ok_or_else(refused)?, bytes)?;
    storage::atomic(record, &storage::encode(&receipt)?)?;
    if target != destination(checkout, path)? {
        return Err(conflict());
    }
    temp.persist_noclobber(&target)
        .map_err(|error| publication(&error.error))?;
    Ok(target)
}

#[cfg(unix)]
pub(super) fn cleanup(record: &Path) -> Result<()> {
    let receipt: Receipt = storage::decode(&storage::read(record)?)?;
    // A moved project, replaced checkout, changed ignore rules, or developer
    // replacement leaves the path outside the recorded owner's authority.
    let Ok(path) = destination(&receipt.checkout, &receipt.path) else {
        return Ok(());
    };
    if observe(&path)
        .is_ok_and(|observed| observed.is_some_and(|actual| matches(&receipt, &actual)))
    {
        match fs::remove_file(path) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
    }
    Ok(())
}

pub(super) fn sync(checkout: &Binding, path: &str, bytes: &[u8], directory: &Path) -> Result<()> {
    let target = destination(checkout, path)?;
    let digest = crate::execution::process::digest(&(&checkout.identity, path))?;
    let lock = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(directory.join(format!("{digest}.lock")))?;
    lock.try_lock()
        .map_err(|_| Error::new("secret_file_busy", "secret file sync is in progress"))?;
    let record = directory.join(format!("{digest}.json"));
    let before = observe(&target)?;
    let previous = if let Some(actual) = &before {
        let candidates: Vec<Receipt> = storage::read(&record)
            .and_then(|bytes| storage::decode(&bytes))
            .map_err(|_| conflict())?;
        Some(
            candidates
                .into_iter()
                .find(|old| matches(old, actual))
                .ok_or_else(conflict)?,
        )
    } else {
        None
    };
    let (temporary, receipt) = prepare(checkout, path, directory, bytes)?;
    let mut candidates = vec![receipt];
    candidates.extend(previous);
    // Both identities are valid until the atomic publication has completed.
    storage::atomic(&record, &storage::encode(&candidates)?)?;
    if target != destination(checkout, path)? || observe(&target)? != before {
        return Err(conflict());
    }
    if before.is_some() {
        temporary
            .persist(&target)
            .map_err(|error| publication(&error.error))?;
    } else {
        temporary
            .persist_noclobber(&target)
            .map_err(|error| publication(&error.error))?;
    }
    Ok(())
}

fn publication(error: &std::io::Error) -> Error {
    if error.kind() == std::io::ErrorKind::AlreadyExists {
        return conflict();
    }
    if error.kind() == std::io::ErrorKind::CrossesDevices {
        return Error::new(
            "secret_file_destination",
            "atomic checkout writes require private Hub storage on the same filesystem",
        );
    }
    Error::new(
        "secret_file_destination",
        "could not publish the declared secret file",
    )
}
