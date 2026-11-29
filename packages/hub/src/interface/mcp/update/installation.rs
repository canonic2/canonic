//! Installer-owned durable executable images and bounded atomic update signals.
use super::{RESIDENT, Result, WIRE};
use canonic_mcp_kit::worker::installation as shared;
use fs2::FileExt;
pub(super) use shared::{Image, RECEIPT_BYTES};
use std::{
    fs::{self, File},
    io::{Read, Write},
    path::{Path, PathBuf},
    time::Instant,
};

const LIMIT: u64 = 512 * 1024 * 1024;
const IMAGE_STORE: &str = ".hub-mcp";
#[cfg(unix)]
pub(crate) const HANDOVER_IMAGE_OUTSIDE_INSTALLATION: &str =
    "candidate is outside this Hub installation";
fn image_name() -> &'static str {
    if cfg!(windows) { "hub.exe" } else { "hub" }
}
pub(super) fn current_executable() -> Result<PathBuf> {
    Ok(canonic_process_kit::endpoint::local_path(
        std::env::current_exe()?.canonicalize()?,
    )?)
}

fn image_directory(executable: &Path) -> Option<&Path> {
    let directory = executable.parent()?;
    directory
        .parent()?
        .ends_with(IMAGE_STORE)
        .then_some(directory)
}

/// Bind a different executable path to the current installation receipt.
/// The running image may be pinned at an older digest in that store.
#[cfg(unix)]
pub(crate) fn verify_handover_image(
    running: &Path,
    candidate: &Path,
    until: Instant,
) -> Result<(PathBuf, String, File)> {
    let anchor = image_directory(running)
        .filter(|directory| {
            running.ends_with(image_name())
                && directory
                    .file_name()
                    .and_then(std::ffi::OsStr::to_str)
                    .is_some_and(shared::valid_digest)
        })
        .and_then(|directory| directory.ancestors().nth(2))
        .map_or_else(|| running.to_owned(), |parent| parent.join(image_name()));
    let image =
        read(&anchor)?.ok_or_else(|| anyhow::anyhow!("no receipt for this Hub installation"))?;
    anyhow::ensure!(
        candidate == anchor || candidate == image.image,
        "{HANDOVER_IMAGE_OUTSIDE_INSTALLATION}"
    );
    let lease = hold_image(&image)?;
    verify(&image, until)?;
    if candidate == anchor {
        anyhow::ensure!(
            digest(candidate, until)? == image.digest,
            "installed executable differs from its receipt"
        );
    }
    Ok((image.image, image.digest, lease))
}

pub(super) fn digest(path: &Path, until: Instant) -> Result<String> {
    anyhow::ensure!(
        fs::symlink_metadata(path)?.is_file(),
        "executable must be a regular file"
    );
    let mut file = crate::workspaces::storage::options()
        .read(true)
        .open(path)?;
    anyhow::ensure!(
        file.metadata()?.len() <= LIMIT,
        "executable exceeds validation budget"
    );
    let mut hash = ring::digest::Context::new(&ring::digest::SHA256);
    let mut buffer = vec![0; 65536];
    loop {
        anyhow::ensure!(Instant::now() < until, "executable validation deadline");
        let count = file.read(&mut buffer)?;
        if count == 0 {
            break;
        }
        hash.update(&buffer[..count]);
    }
    Ok(hash
        .finish()
        .as_ref()
        .iter()
        .fold(String::with_capacity(64), |mut text, byte| {
            use std::fmt::Write;
            write!(text, "{byte:02x}").expect("string write");
            text
        }))
}

pub(super) fn read(anchor: &Path) -> Result<Option<Image>> {
    Ok(shared::read(anchor, IMAGE_STORE, image_name())?)
}

pub(super) fn verify(image: &Image, until: Instant) -> Result<()> {
    let folder = image
        .image
        .parent()
        .ok_or_else(|| anyhow::anyhow!("missing image folder"))?;
    canonic_process_kit::endpoint::prepare_directory(
        folder
            .parent()
            .ok_or_else(|| anyhow::anyhow!("missing image store"))?,
    )?;
    canonic_process_kit::endpoint::prepare_directory(folder)?;
    anyhow::ensure!(
        canonic_process_kit::endpoint::local_path(image.image.canonicalize()?)? == image.image,
        "redirected executable image"
    );
    anyhow::ensure!(
        digest(&image.image, until)? == image.digest,
        "executable image changed"
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        let metadata = fs::metadata(&image.image)?;
        anyhow::ensure!(
            metadata.uid() == nix::unistd::geteuid().as_raw()
                && metadata.permissions().mode() & 0o7777 == 0o500,
            "executable image must be private and executable"
        );
    }
    Ok(())
}

pub(super) fn publish(anchor: &Path) -> Result<Image> {
    let anchor = canonic_process_kit::endpoint::local_path(anchor.canonicalize()?)?;
    let until = Instant::now() + std::time::Duration::from_secs(30);
    let checksum = digest(&anchor, until)?;
    anyhow::ensure!(
        digest(&std::env::current_exe()?, until)? == checksum,
        "installer must run the installed executable"
    );
    let parent = anchor
        .parent()
        .ok_or_else(|| anyhow::anyhow!("installation parent missing"))?;
    let store = canonic_process_kit::endpoint::prepare_directory(parent.join(IMAGE_STORE))?;
    let writer = crate::workspaces::storage::options()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(store.join("publication.lock"))?;
    FileExt::try_lock_exclusive(&writer)
        .map_err(|_| anyhow::anyhow!("installation publication busy; retry publication"))?;
    let root = canonic_process_kit::endpoint::prepare_directory(store.join(&checksum))?;
    let lease_path = root.join("use.lock");
    crate::workspaces::storage::options()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&lease_path)?;
    let image = root.join(image_name());
    if !image.exists() {
        let mut pending = tempfile::Builder::new()
            .prefix("hub-image-")
            .tempfile_in(&root)?;
        let mut source = File::open(&anchor)?;
        std::io::copy(&mut source, &mut pending)?;
        pending.flush()?;
        crate::workspaces::storage::sync(pending.as_file())?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(pending.path(), fs::Permissions::from_mode(0o500))?;
        }
        // An existing immutable image wins a concurrent identical publication.
        match pending.persist_noclobber(&image) {
            Ok(_) => {}
            Err(error) if error.error.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error.error.into()),
        }
    }
    let selected = Image {
        format: 1,
        anchor: anchor.clone(),
        image,
        digest: checksum,
        build: env!("CARGO_PKG_VERSION").into(),
        resident: RESIDENT.into(),
        wire: WIRE,
    };
    verify(&selected, until)?;
    let bytes = canonic_mcp_kit::worker::wire::encode(&selected, RECEIPT_BYTES)?;
    #[cfg(unix)]
    crate::workspaces::storage::atomic(&shared::receipt_path(&selected.anchor), &bytes)?;
    #[cfg(windows)]
    crate::integrations::mcp_project::publish(
        parent,
        shared::receipt_path(&selected.anchor)
            .file_name()
            .map(Path::new)
            .ok_or_else(|| anyhow::anyhow!("receipt name"))?,
        &bytes,
        true,
    )?;
    retire_unused(
        root.parent()
            .ok_or_else(|| anyhow::anyhow!("image store parent"))?,
        &selected.image,
    )?;
    Ok(selected)
}

/// Every process executing an immutable image pins it, including managers and
/// guards that outlive the implementation worker that started them.
pub(super) fn hold_current() -> Result<Option<File>> {
    let executable = current_executable()?;
    let Some(folder) = image_directory(&executable) else {
        return Ok(None);
    };
    let lease = crate::workspaces::storage::options()
        .read(true)
        .write(true)
        .open(folder.join("use.lock"))?;
    FileExt::try_lock_shared(&lease).map_err(|_| {
        anyhow::anyhow!("installation image is retiring; invoke the installed hub command again")
    })?;
    Ok(Some(lease))
}

pub(super) fn hold_image(image: &Image) -> Result<File> {
    let lease = crate::workspaces::storage::options()
        .read(true)
        .write(true)
        .open(
            image
                .image
                .parent()
                .ok_or_else(|| anyhow::anyhow!("image parent"))?
                .join("use.lock"),
        )?;
    FileExt::try_lock_shared(&lease)?;
    Ok(lease)
}

fn retire_unused(store: &Path, selected: &Path) -> Result<()> {
    for entry in fs::read_dir(store)? {
        let entry = entry?;
        let folder = entry.path();
        if folder == selected.parent().expect("image parent") || !entry.file_type()?.is_dir() {
            continue;
        }
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        if !shared::valid_digest(name) {
            continue;
        }
        let entries = fs::read_dir(&folder)?.collect::<std::io::Result<Vec<_>>>()?;
        if entries.iter().any(|entry| {
            entry.file_name() != image_name()
                && entry.file_name() != "use.lock"
                && !staging_name(&entry.file_name())
                || !entry.file_type().is_ok_and(|kind| kind.is_file())
        }) {
            continue;
        }
        let Ok(lock) = crate::workspaces::storage::options()
            .read(true)
            .write(true)
            .open(folder.join("use.lock"))
        else {
            continue;
        };
        if FileExt::try_lock_exclusive(&lock).is_err() {
            continue;
        }
        // Windows keeps executing images open; inability to retire one is a
        // retained obligation, not permission to kill a process or unlink a lease.
        match fs::remove_file(folder.join(image_name())) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => continue,
        }
        for entry in &entries {
            if staging_name(&entry.file_name()) {
                let _ = fs::remove_file(entry.path());
            }
        }
        drop(lock);
        let _ = fs::remove_file(folder.join("use.lock"));
        let _ = fs::remove_dir(folder);
    }
    Ok(())
}

fn staging_name(name: &std::ffi::OsStr) -> bool {
    name.to_str()
        .and_then(|name| {
            name.strip_prefix("hub-image-")
                .or_else(|| name.strip_prefix(".tmp"))
        })
        .is_some_and(|suffix| {
            suffix.len() == 6 && suffix.bytes().all(|b| b.is_ascii_alphanumeric())
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn image_digest_matches_receipts_written_by_the_previous_sha256_implementation() {
        let temp = tempfile::tempdir().unwrap();
        let image = temp.path().join(image_name());
        let bytes = vec![b'x'; 150_000];
        fs::write(&image, &bytes).unwrap();
        assert_eq!(
            digest(&image, Instant::now() + super::super::BUDGET).unwrap(),
            crate::interface::hash::digest(&bytes)
        );
    }

    #[test]
    fn image_collection_removes_interrupted_staging_but_preserves_leases_and_unknown_files() {
        let temp = tempfile::tempdir().unwrap();
        let folder = |letter: &str, image: bool| {
            let folder = temp.path().join(letter.repeat(64));
            fs::create_dir(&folder).unwrap();
            fs::write(folder.join("use.lock"), b"").unwrap();
            if image {
                fs::write(folder.join(image_name()), b"fixture image").unwrap();
            }
            fs::write(folder.join("hub-image-abc123"), b"interrupted copy").unwrap();
            folder
        };
        let selected = folder("a", true);
        let partial = folder("b", false);
        let retired = folder("c", true);
        fs::write(retired.join(".tmpabc123"), b"legacy interrupted copy").unwrap();
        let unknown = folder("d", true);
        fs::write(unknown.join("keep.txt"), b"unrecognized").unwrap();
        let pinned = folder("e", true);
        let lease = File::options()
            .read(true)
            .write(true)
            .open(pinned.join("use.lock"))
            .unwrap();
        FileExt::try_lock_shared(&lease).unwrap();
        retire_unused(temp.path(), &selected.join(image_name())).unwrap();
        assert!(selected.join(image_name()).is_file());
        assert!(!partial.exists());
        assert!(!retired.exists());
        assert_eq!(fs::read(unknown.join("keep.txt")).unwrap(), b"unrecognized");
        assert!(pinned.join(image_name()).is_file());
        drop(lease);
        retire_unused(temp.path(), &selected.join(image_name())).unwrap();
        assert!(!pinned.exists());
    }
}
