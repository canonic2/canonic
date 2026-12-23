//! Host-side file I/O is separate from the sandboxed child process.
//! Do not follow links left by a previous step or replace an existing file.
use std::fs::File;
use std::io::{self, ErrorKind};
use std::path::Path;

pub(in crate::goal::run) fn open(root: &Path, relative: &str, create: bool) -> io::Result<File> {
    if !crate::goal::syntax::safe_relative_path(relative) {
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

#[test]
fn host_file_access_is_relative_and_create_never_replaces() {
    use std::io::{Read, Write};
    let dir = tempfile::tempdir().unwrap();
    let path = "a/b/greeting.txt";
    open(dir.path(), path, true)
        .unwrap()
        .write_all(b"hello")
        .unwrap();
    assert!(open(dir.path(), path, true).is_err());
    let mut value = String::new();
    open(dir.path(), path, false)
        .unwrap()
        .read_to_string(&mut value)
        .unwrap();
    assert_eq!(value, "hello");
    assert!(open(dir.path(), "a/b", false).is_err());
    assert!(open(dir.path(), "../outside.txt", false).is_err());
}
