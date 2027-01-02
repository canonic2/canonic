//! Host-side file I/O is separate from the sandboxed child process.
//! Do not follow links left by a previous step or replace an existing file.
use std::fs::File;
use std::io::{self, ErrorKind};
use std::path::Path;

pub use canonic_workflow_kit_engine::safe_relative_path;

/// Open a file beneath a trusted run root. New files are private and exclusive.
///
/// # Errors
/// Refuses invalid paths, links, non-files and attempts to replace a file.
pub fn open(root: &Path, relative: &str, create: bool) -> io::Result<File> {
    if !safe_relative_path(relative) {
        return Err(ErrorKind::InvalidInput.into());
    }
    let mut parts = relative.split('/');
    let name = parts.next_back().ok_or(ErrorKind::InvalidInput)?;
    let file = child(root, parts, name, create)?;
    if !file.metadata()?.is_file() {
        return Err(ErrorKind::InvalidInput.into());
    }
    Ok(file)
}

#[cfg(unix)]
fn child<'a>(
    root: &Path,
    parts: impl Iterator<Item = &'a str>,
    name: &str,
    create: bool,
) -> io::Result<File> {
    use rustix::fs::{Mode, OFlags, mkdirat, open, openat};
    let flags = OFlags::CLOEXEC | OFlags::NOFOLLOW;
    let dir = flags | OFlags::DIRECTORY | OFlags::RDONLY;
    let mut fd = open(root, dir, Mode::empty())?;
    for part in parts {
        if create
            && let Err(e) = mkdirat(&fd, part, Mode::RWXU)
            && e != rustix::io::Errno::EXIST
        {
            return Err(e.into());
        }
        fd = openat(&fd, part, dir, Mode::empty())?;
    }
    let access = if create {
        OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL
    } else {
        OFlags::RDONLY | OFlags::NONBLOCK
    };
    Ok(File::from(openat(
        &fd,
        name,
        flags | access,
        Mode::RUSR | Mode::WUSR,
    )?))
}

#[cfg(windows)]
fn child<'a>(
    root: &Path,
    parts: impl Iterator<Item = &'a str>,
    name: &str,
    create: bool,
) -> io::Result<File> {
    use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
        FILE_SHARE_READ,
    };
    // Retain handles without write or delete sharing until the final open.
    // Check each handle itself before traversing the next component.
    let mut parents = Vec::new();
    let mut path = root.to_owned();
    for part in std::iter::once("").chain(parts) {
        if !part.is_empty() {
            path.push(part);
        }
        if create
            && !part.is_empty()
            && let Err(e) = std::fs::create_dir(&path)
            && e.kind() != ErrorKind::AlreadyExists
        {
            return Err(e);
        }
        let parent = File::options()
            .read(true)
            .share_mode(FILE_SHARE_READ)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
            .open(&path)?;
        let meta = parent.metadata()?;
        if !meta.is_dir() || meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Err(ErrorKind::InvalidInput.into());
        }
        parents.push(parent);
    }
    let file = File::options()
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .read(!create)
        .write(create)
        .create_new(create)
        .open(path.join(name))?;
    drop(parents);
    if file.metadata()?.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return Err(ErrorKind::InvalidInput.into());
    }
    Ok(file)
}

/// Read one bounded artifact for the host to redact and publish. Hold the opened
/// file throughout capture. Do not trust a previous stat of a child-owned path.
///
/// # Errors
/// Fails on unsafe paths, I/O failure or budget exhaustion.
pub fn capture(root: &Path, relative: &str, remaining: &mut usize) -> io::Result<Vec<u8>> {
    use std::io::Read;
    let mut bytes = Vec::new();
    let limit = u64::try_from(*remaining)
        .unwrap_or(u64::MAX)
        .saturating_add(1);
    open(root, relative, false)?
        .take(limit)
        .read_to_end(&mut bytes)?;
    *remaining = remaining
        .checked_sub(bytes.len())
        .ok_or(ErrorKind::FileTooLarge)?;
    Ok(bytes)
}

#[test]
fn host_file_access_is_relative_and_create_never_replaces() {
    use std::io::{Read, Write};
    let dir = tempfile::tempdir().expect("fixture file");
    let path = "a/b/greeting.txt";
    open(dir.path(), path, true)
        .expect("fixture file")
        .write_all(b"hello")
        .expect("fixture file");
    assert!(open(dir.path(), path, true).is_err());
    let mut value = String::new();
    open(dir.path(), path, false)
        .expect("fixture file")
        .read_to_string(&mut value)
        .expect("fixture file");
    assert_eq!(value, "hello");
    let mut budget = 5;
    assert_eq!(
        capture(dir.path(), path, &mut budget).expect("capture"),
        b"hello"
    );
    assert_eq!(budget, 0);
    assert!(capture(dir.path(), path, &mut budget).is_err());
    assert!(open(dir.path(), "a/b", false).is_err());
    assert!(open(dir.path(), "../outside.txt", false).is_err());
}
