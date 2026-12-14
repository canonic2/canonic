//! Verify the versioned release package selected by the public installer.
use super::{BUDGET, EXECUTABLE, ImageStamp, Installation, failure, installation};
use crate::error::Result;
use serde::Deserialize;
use std::{
    fs::{self, OpenOptions},
    io::Read as _,
    os::unix::fs::{MetadataExt as _, OpenOptionsExt as _},
    path::{Path, PathBuf},
    time::Instant,
};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Receipt {
    format: u32,
    product: String,
    version: String,
    target: String,
    archive_sha256: String,
    binary_sha256: Option<String>,
}

#[derive(Deserialize)]
struct Manifest {
    product: String,
    version: String,
    target: String,
    binary_sha256: String,
}

fn owned(metadata: &fs::Metadata) -> bool {
    // SAFETY: this is a read-only effective-user query.
    metadata.uid() == unsafe { libc::geteuid() } && metadata.mode() & 0o022 == 0
}

fn read<T: serde::de::DeserializeOwned>(path: &Path) -> Result<T> {
    const LIMIT: u64 = 16 * 1024;
    let failed = || failure("The Testrun release package metadata could not be verified");
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .map_err(|_| failed())?;
    let metadata = file.metadata().map_err(|_| failed())?;
    if !metadata.is_file() || !owned(&metadata) || metadata.len() > LIMIT {
        return Err(failed());
    }
    let mut bytes = Vec::new();
    file.take(LIMIT + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| failed())?;
    if bytes.len() as u64 > LIMIT {
        return Err(failed());
    }
    serde_json::from_slice(&bytes).map_err(|_| failed())
}

fn layout(executable: &Path) -> Option<(&Path, PathBuf)> {
    let bin = executable.parent().filter(|bin| bin.ends_with("bin"))?;
    let package = bin.parent()?;
    let releases = package
        .parent()
        .filter(|releases| releases.ends_with("share/testrun/releases"))?;
    let prefix = releases.ancestors().nth(3)?;
    executable
        .ends_with(EXECUTABLE)
        .then(|| (package, prefix.join("bin").join(EXECUTABLE)))
}

pub(super) fn selected(anchor: &Path) -> Result<Option<Installation>> {
    if !fs::symlink_metadata(anchor)
        .is_ok_and(|metadata| metadata.is_symlink() && metadata.uid() == unsafe { libc::geteuid() })
    {
        return Ok(None);
    }
    let executable =
        fs::canonicalize(anchor).map_err(|_| failure("The Testrun launcher is unavailable"))?;
    let Some((_, expected)) = layout(&executable) else {
        return Ok(None);
    };
    if anchor != expected {
        return Err(failure("The Testrun launcher selects another installation"));
    }
    running(&executable)
}

pub(super) fn running(executable: &Path) -> Result<Option<Installation>> {
    let Some((directory, anchor)) = layout(executable) else {
        return Ok(None);
    };
    let failed = || failure("The Testrun release package differs from its installation receipt");
    let receipt: Receipt = read(&directory.join(".canonic-installation.json"))?;
    if receipt.format == 1 {
        // A legacy receipt attests to an archive that the installer discarded.
        // Its package may still run normally, but cannot authorize a handover.
        return Ok(None);
    }
    let pinned_digest = receipt
        .binary_sha256
        .as_deref()
        .filter(|digest| installation::valid_digest(digest))
        .ok_or_else(failed)?;
    let manifest: Manifest = read(&directory.join("BUILD.json"))?;
    let target = format!("{}-apple-darwin", std::env::consts::ARCH);
    let expected = format!("testrun-{}-{target}", receipt.version);
    if receipt.format != 2
        || receipt.product != "testrun"
        || manifest.product != receipt.product
        || manifest.version != receipt.version
        || receipt.target != target
        || manifest.target != target
        || !directory.ends_with(expected)
        || !installation::valid_digest(&receipt.archive_sha256)
        || manifest.binary_sha256 != pinned_digest
    {
        return Err(failed());
    }
    for path in [
        directory,
        executable
            .parent()
            .expect("package executable has a bin directory"),
        executable,
    ] {
        if !fs::symlink_metadata(path)
            .is_ok_and(|metadata| !metadata.file_type().is_symlink() && owned(&metadata))
        {
            return Err(failed());
        }
    }
    let stamp = ImageStamp::read(executable)?;
    if installation::digest(executable, Instant::now() + BUDGET)
        .ok()
        .as_deref()
        != Some(pinned_digest)
    {
        return Err(failed());
    }
    let installation = Installation {
        executable: executable.to_owned(),
        anchor,
        build: receipt.version,
        resident: None,
        _lease: None,
        stamp,
    };
    installation.revalidate()?;
    Ok(Some(installation))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use sha2::{Digest as _, Sha256};
    use std::os::unix::fs::symlink;

    #[test]
    fn candidate_requires_the_installer_to_pin_the_executable() {
        let root = tempfile::tempdir().unwrap();
        let prefix = root.path().canonicalize().unwrap();
        let target = format!("{}-apple-darwin", std::env::consts::ARCH);
        let package = prefix
            .join("share/testrun/releases")
            .join(format!("testrun-1.2.3-{target}"));
        let executable = package.join("bin/testrun");
        let anchor = prefix.join("bin/testrun");
        fs::create_dir_all(package.join("bin")).unwrap();
        fs::create_dir(prefix.join("bin")).unwrap();
        symlink(&executable, &anchor).unwrap();

        let write_package = |bytes: &[u8]| {
            let digest = crate::hex::encode(&Sha256::digest(bytes));
            fs::write(&executable, bytes).unwrap();
            fs::write(
                package.join("BUILD.json"),
                json!({"product":"testrun","version":"1.2.3","target":target,"binary_sha256":digest}).to_string(),
            ).unwrap();
            digest
        };
        let digest = write_package(b"original image");
        let receipt_path = package.join(".canonic-installation.json");
        let mut receipt = json!({"format":1,"product":"testrun","version":"1.2.3","target":target,"archiveSha256":"a".repeat(64)});
        fs::write(&receipt_path, receipt.to_string()).unwrap();
        assert!(selected(&anchor).unwrap().is_none());

        receipt["format"] = json!(2);
        receipt["binarySha256"] = json!(digest);
        fs::write(&receipt_path, receipt.to_string()).unwrap();
        assert_eq!(selected(&anchor).unwrap().unwrap().build, "1.2.3");

        write_package(b"substituted image");
        assert!(matches!(selected(&anchor), Err(error) if error.code == "HANDOVER_FAILED"));
        assert_eq!(
            fs::read_to_string(receipt_path).unwrap(),
            receipt.to_string()
        );
    }
}
