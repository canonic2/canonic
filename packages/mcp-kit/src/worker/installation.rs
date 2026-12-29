//! Bounded installation receipts for product-owned executable image stores.

use super::wire;
use canonic_supervisor_kit::version::Version;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File},
    io::{self, Read, Seek, Write},
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
    time::{Duration, Instant},
};

#[cfg(test)]
mod tests;

/// Maximum bytes in one installation receipt.
pub const RECEIPT_BYTES: usize = 16 * 1024;
const IMAGE_BYTES: u64 = 512 * 1024 * 1024;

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
    let image = read_publication(anchor, store, executable)?;
    if image
        .as_ref()
        .is_some_and(|image| image.wire != wire::VERSION)
    {
        return Err(io::Error::other("foreign MCP installation receipt"));
    }
    Ok(image)
}

fn read_publication(anchor: &Path, store: &str, executable: &str) -> io::Result<Option<Image>> {
    let path = receipt_path(anchor);
    let metadata = match fs::symlink_metadata(&path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    check_metadata(&metadata)?;
    let file = open_regular(&path)?;
    check_metadata(&file.metadata()?)?;
    let mut bytes = Vec::new();
    file.take((RECEIPT_BYTES + 1) as u64)
        .read_to_end(&mut bytes)?;
    let image: Image = wire::decode(&bytes, RECEIPT_BYTES)
        .map_err(|_| io::Error::other("invalid MCP installation receipt"))?;
    let expected = parent(anchor)?
        .join(store)
        .join(&image.digest)
        .join(executable);
    if image.format != 1 || image.anchor != anchor {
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

/// Read an installation publication newer than the active worker build.
///
/// This only selects a candidate. Launchers still authenticate the image and
/// compare its wire version and resident contract before allowing it to
/// execute requests.
///
/// # Errors
/// Returns receipt errors or an invalid active build version.
pub fn read_newer(
    anchor: &Path,
    store: &str,
    executable: &str,
    active_build: &str,
) -> io::Result<Option<Image>> {
    let active = Version::parse(active_build).map_err(io::Error::other)?;
    let Some(image) = read_publication(anchor, store, executable)? else {
        return Ok(None);
    };
    let offered = Version::parse(&image.build).map_err(io::Error::other)?;
    Ok(offered.is_newer_than(&active).then_some(image))
}

/// Hash a regular executable under a byte and time budget.
///
/// # Errors
/// Refuses nonregular files and reads exceeding either budget.
pub fn digest(path: &Path, until: Instant) -> io::Result<String> {
    if !fs::symlink_metadata(path)?.is_file() {
        return Err(io::Error::other("executable must be a regular file"));
    }
    digest_file(&open_regular(path)?, until)
}

fn digest_file(file: &File, until: Instant) -> io::Result<String> {
    let metadata = file.metadata()?;
    if !metadata.is_file() || metadata.len() > IMAGE_BYTES {
        return Err(io::Error::other(
            "executable exceeds validation budget or is not regular",
        ));
    }
    let mut input = file.take(IMAGE_BYTES + 1);
    let mut hash = Sha256::new();
    let mut buffer = vec![0; 65536];
    loop {
        if Instant::now() >= until {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "executable validation deadline",
            ));
        }
        let count = input.read(&mut buffer)?;
        if input.limit() == 0 {
            return Err(io::Error::other("executable exceeds validation budget"));
        }
        if count == 0 {
            return Ok(crate::content::hex(&hash.finalize()));
        }
        hash.update(&buffer[..count]);
    }
}

/// Verify the executable image declared by a receipt before launching it.
///
/// # Errors
/// Refuses redirected, modified and, on Unix, nonprivate executable images.
pub fn verify(image: &Image, until: Instant) -> io::Result<()> {
    use canonic_supervisor_kit::endpoint::{local_path, prepare_directory};

    let folder = parent(&image.image)?;
    prepare_directory(parent(folder)?).map_err(io::Error::other)?;
    prepare_directory(folder).map_err(io::Error::other)?;
    let canonical = local_path(image.image.canonicalize()?).map_err(io::Error::other)?;
    if canonical != image.image || digest(&image.image, until)? != image.digest {
        return Err(io::Error::other("redirected or modified executable image"));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let metadata = fs::metadata(&image.image)?;
        if metadata.uid() != rustix::process::geteuid().as_raw()
            || metadata.mode() & 0o7777 != 0o500
        {
            return Err(io::Error::other(
                "executable image must be private and executable",
            ));
        }
    }
    Ok(())
}

/// Hold the immutable image while a native process may execute it.
///
/// # Errors
/// Refuses missing leases or an image being retired.
pub fn hold_image(image: &Image) -> io::Result<File> {
    hold_image_at(&image.image)
}

/// Hold an already validated cached executable while running from it.
///
/// # Errors
/// Refuses missing leases or an image being retired.
pub fn hold_image_at(path: &Path) -> io::Result<File> {
    let lease = private_options().open(parent(path)?.join("use.lock"))?;
    lease.try_lock_shared().map_err(io::Error::other)?;
    Ok(lease)
}

/// A content-addressed executable and its shared deletion lease.
pub struct CachedExecutable {
    pub path: PathBuf,
    pub digest: String,
    pub lease: File,
}

/// Pin an executable selected by a product's authenticated installation
/// mechanism. The open file must be the exact authorized source. The store
/// is private to the account and dedicated to this executable name.
///
/// # Errors
/// Refuses unsafe names, conflicting publication, or a changed or invalid
/// source. Validation and copying honor the supplied absolute deadline.
pub fn cache_selected(
    store: &Path,
    mut source: File,
    executable: &str,
    until: Instant,
) -> io::Result<CachedExecutable> {
    use canonic_supervisor_kit::endpoint::prepare_directory;

    if !matches!(Path::new(executable).components().next(), Some(std::path::Component::Normal(name)) if name == executable)
    {
        return Err(io::Error::other("invalid executable basename"));
    }
    source.rewind()?;
    let digest = digest_file(&source, until)?;
    source.rewind()?;
    let store = prepare_directory(store).map_err(io::Error::other)?;
    let publisher = private_options()
        .create(true)
        .open(store.join("publication.lock"))?;
    loop {
        match publisher.try_lock() {
            Ok(()) => break,
            Err(fs::TryLockError::WouldBlock) => {
                let left = until.saturating_duration_since(Instant::now());
                if left.is_zero() {
                    return Err(io::Error::new(
                        io::ErrorKind::TimedOut,
                        "executable cache publication deadline",
                    ));
                }
                std::thread::sleep(left.min(Duration::from_millis(20)));
            }
            Err(fs::TryLockError::Error(error)) => return Err(error),
        }
    }
    let root = prepare_directory(store.join(&digest)).map_err(io::Error::other)?;
    private_options().create(true).open(root.join("use.lock"))?;
    let path = root.join(executable);
    if !path.exists() {
        let pending = StagedFile::write(&path, |file| {
            let mut source = source.take(IMAGE_BYTES + 1);
            let mut buffer = vec![0; 65536];
            loop {
                if Instant::now() >= until {
                    return Err(io::Error::new(
                        io::ErrorKind::TimedOut,
                        "executable copy deadline",
                    ));
                }
                let count = source.read(&mut buffer)?;
                if source.limit() == 0 {
                    return Err(io::Error::other("executable exceeds validation budget"));
                }
                if count == 0 {
                    break;
                }
                file.write_all(&buffer[..count])?;
            }
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                file.set_permissions(fs::Permissions::from_mode(0o500))?;
            }
            Ok(())
        })?;
        if self::digest(&pending.0, until)? != digest {
            return Err(io::Error::other(
                "selected executable changed during staging",
            ));
        }
        pending.commit(&path)?;
    }
    let lease = hold_image_at(&path)?;
    retire_unused(&store, &root, executable)?;
    Ok(CachedExecutable {
        path,
        digest,
        lease,
    })
}

/// Publish an immutable image and replace the installation receipt atomically.
/// The installed executable itself must invoke publication after installation.
///
/// # Errors
/// Refuses concurrent publication and unverifiable installations or images.
pub fn publish(
    anchor: &Path,
    store: &str,
    executable: &str,
    build: &str,
    resident: &str,
) -> io::Result<Image> {
    publish_from(
        anchor,
        &std::env::current_exe()?,
        store,
        executable,
        build,
        resident,
    )
}

fn publish_from(
    anchor: &Path,
    running: &Path,
    store: &str,
    executable: &str,
    build: &str,
    resident: &str,
) -> io::Result<Image> {
    use canonic_supervisor_kit::endpoint::{local_path, prepare_directory};

    Version::parse(build).map_err(io::Error::other)?;
    let anchor = local_path(anchor.canonicalize()?).map_err(io::Error::other)?;
    let until = Instant::now() + Duration::from_secs(30);
    let checksum = digest(&anchor, until)?;
    if digest(running, until)? != checksum {
        return Err(io::Error::other(
            "publisher must run the installed executable",
        ));
    }
    let store = prepare_directory(parent(&anchor)?.join(store)).map_err(io::Error::other)?;
    let publisher = private_options()
        .create(true)
        .open(store.join("publication.lock"))?;
    publisher.try_lock().map_err(io::Error::other)?;
    let root = prepare_directory(store.join(&checksum)).map_err(io::Error::other)?;
    private_options().create(true).open(root.join("use.lock"))?;
    let image = Image {
        format: 1,
        image: root.join(executable),
        anchor,
        digest: checksum,
        build: build.into(),
        resident: resident.into(),
        wire: wire::VERSION,
    };
    if !image.image.exists() {
        let mut source = open_regular(&image.anchor)?.take(IMAGE_BYTES + 1);
        let pending = StagedFile::write(&image.image, |file| {
            if io::copy(&mut source, file)? > IMAGE_BYTES {
                return Err(io::Error::other("executable exceeds validation budget"));
            }
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                file.set_permissions(fs::Permissions::from_mode(0o500))?;
            }
            Ok(())
        })?;
        if digest(&pending.0, until)? != image.digest {
            return Err(io::Error::other(
                "installed executable changed during publication",
            ));
        }
        fs::hard_link(&pending.0, &image.image)?;
        #[cfg(unix)]
        File::open(&root)?.sync_all()?;
    }
    verify(&image, until)?;
    let bytes = wire::encode(&image, RECEIPT_BYTES).map_err(io::Error::other)?;
    let receipt = receipt_path(&image.anchor);
    StagedFile::write(&receipt, |file| file.write_all(&bytes))?.commit(&receipt)?;
    retire_unused(&store, &root, executable)?;
    Ok(image)
}

fn retire_unused(store: &Path, active: &Path, executable: &str) -> io::Result<()> {
    for entry in fs::read_dir(store)? {
        let entry = entry?;
        let folder = entry.path();
        if folder == active
            || !entry.file_type()?.is_dir()
            || !entry.file_name().to_str().is_some_and(valid_digest)
        {
            continue;
        }
        let lease_path = folder.join("use.lock");
        let Ok(lease) = private_options().open(&lease_path) else {
            continue;
        };
        if lease.try_lock().is_err() {
            continue;
        }
        let files = fs::read_dir(&folder)?.collect::<io::Result<Vec<_>>>()?;
        if files.iter().any(|entry| {
            let name = entry.file_name();
            !entry.file_type().is_ok_and(|kind| kind.is_file())
                || name != executable && name != "use.lock" && !StagedFile::matches(&name)
        }) {
            continue;
        }
        match fs::remove_file(folder.join(executable)) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(_) => continue,
        }
        for file in files {
            if StagedFile::matches(&file.file_name()) {
                let _ = fs::remove_file(file.path());
            }
        }
        drop(lease);
        let _ = fs::remove_file(lease_path);
        let _ = fs::remove_dir(folder);
    }
    Ok(())
}

fn parent(path: &Path) -> io::Result<&Path> {
    path.parent()
        .ok_or_else(|| io::Error::other("installation parent missing"))
}

fn private_options() -> fs::OpenOptions {
    let mut options = fs::OpenOptions::new();
    options.read(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600).custom_flags(
            i32::try_from(rustix::fs::OFlags::NOFOLLOW.bits()).expect("O_NOFOLLOW fits"),
        );
    }
    options
}

struct StagedFile(PathBuf);

impl StagedFile {
    fn matches(name: &std::ffi::OsStr) -> bool {
        name.to_str()
            .and_then(|name| name.strip_prefix(".mcp-image-"))
            .and_then(|suffix| suffix.split_once('-'))
            .is_some_and(|(pid, sequence)| {
                pid.parse::<u32>().is_ok() && sequence.parse::<u64>().is_ok()
            })
    }

    fn write(target: &Path, write: impl FnOnce(&mut File) -> io::Result<()>) -> io::Result<Self> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let directory = parent(target)?;
        let mut options = private_options();
        options.create_new(true);
        let (pending, mut file) = loop {
            let sequence = NEXT.fetch_add(1, Ordering::Relaxed);
            let path = directory.join(format!(".mcp-image-{}-{sequence}", std::process::id()));
            match options.open(&path) {
                Ok(file) => break (Self(path), file),
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                Err(error) => return Err(error),
            }
        };
        write(&mut file)?;
        file.sync_all()?;
        Ok(pending)
    }

    fn commit(self, target: &Path) -> io::Result<()> {
        fs::rename(&self.0, target)?;
        #[cfg(unix)]
        File::open(parent(target)?)?.sync_all()?;
        Ok(())
    }
}

impl Drop for StagedFile {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

#[cfg(unix)]
fn open_regular(path: &Path) -> io::Result<File> {
    use rustix::fs::{Mode, OFlags, open};

    // Do not follow a replacement symlink or block on a racing FIFO.
    Ok(File::from(open(
        path,
        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
        Mode::empty(),
    )?))
}

#[cfg(windows)]
fn open_regular(path: &Path) -> io::Result<File> {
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
