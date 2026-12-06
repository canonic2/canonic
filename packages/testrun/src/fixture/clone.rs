//! Copy-on-write tree clones: `clonefile` on APFS, `FICLONE` reflinks on
//! btrfs and XFS, and a byte copy where neither applies. Clones stay on the
//! cache's volume because run roots and the cache share the data root.

use crate::error::{Error, Result};
use std::fs;
use std::path::Path;

/// Clones the directory `source` to `destination`, which must not exist.
/// Returns the method used: `clonefile`, `reflink` or `copy`.
pub(crate) fn clone_tree(source: &Path, destination: &Path) -> Result<&'static str> {
    #[cfg(target_os = "macos")]
    if clonefile(source, destination) {
        return Ok("clonefile");
    }
    let mut all_reflinked = true;
    copy_tree(source, destination, &mut all_reflinked)?;
    Ok(if all_reflinked && cfg!(target_os = "linux") {
        "reflink"
    } else {
        "copy"
    })
}

/// Copies `source` into the existing or new directory `destination`,
/// replacing files with the same relative path.
pub(crate) fn copy_into(source: &Path, destination: &Path) -> Result<()> {
    let mut reflinked = true;
    copy_tree(source, destination, &mut reflinked)
}

#[cfg(target_os = "macos")]
fn clonefile(source: &Path, destination: &Path) -> bool {
    use std::os::unix::ffi::OsStrExt;
    unsafe extern "C" {
        fn clonefile(src: *const libc::c_char, dst: *const libc::c_char, flags: u32)
        -> libc::c_int;
    }
    const CLONE_NOFOLLOW: u32 = 0x0001;
    let (Ok(source), Ok(destination)) = (
        std::ffi::CString::new(source.as_os_str().as_bytes()),
        std::ffi::CString::new(destination.as_os_str().as_bytes()),
    ) else {
        return false;
    };
    // SAFETY: both arguments are NUL-terminated paths valid for the call.
    unsafe { clonefile(source.as_ptr(), destination.as_ptr(), CLONE_NOFOLLOW) == 0 }
}

fn copy_tree(source: &Path, destination: &Path, reflinked: &mut bool) -> Result<()> {
    fs::create_dir_all(destination).map_err(|error| io("create", destination, &error))?;
    let entries = fs::read_dir(source).map_err(|error| io("read", source, &error))?;
    for entry in entries {
        let entry = entry.map_err(|error| io("read", source, &error))?;
        let from = entry.path();
        let to = destination.join(entry.file_name());
        let kind = entry
            .file_type()
            .map_err(|error| io("inspect", &from, &error))?;
        if kind.is_dir() {
            copy_tree(&from, &to, reflinked)?;
        } else if kind.is_symlink() {
            let target = fs::read_link(&from).map_err(|error| io("read link", &from, &error))?;
            let _ = fs::remove_file(&to);
            #[cfg(unix)]
            std::os::unix::fs::symlink(&target, &to).map_err(|error| io("link", &to, &error))?;
            #[cfg(windows)]
            fs::copy(from.parent().unwrap_or(source).join(&target), &to)
                .map(|_| ())
                .map_err(|error| io("copy", &to, &error))?;
        } else {
            let _ = fs::remove_file(&to);
            if !reflink(&from, &to) {
                *reflinked = false;
                fs::copy(&from, &to).map_err(|error| io("copy", &from, &error))?;
            }
        }
    }
    Ok(())
}

#[cfg(target_os = "linux")]
fn reflink(from: &Path, to: &Path) -> bool {
    use std::os::fd::AsRawFd;
    const FICLONE: libc::c_ulong = 0x4004_9409;
    let (Ok(source), Ok(target)) = (fs::File::open(from), fs::File::create(to)) else {
        return false;
    };
    // SAFETY: both descriptors are open for the duration of the call.
    let cloned = unsafe { libc::ioctl(target.as_raw_fd(), FICLONE, source.as_raw_fd()) } == 0;
    if cloned {
        if let Ok(metadata) = source.metadata() {
            let _ = target.set_permissions(metadata.permissions());
        }
    } else {
        drop(target);
        let _ = fs::remove_file(to);
    }
    cloned
}

#[cfg(not(target_os = "linux"))]
fn reflink(_from: &Path, _to: &Path) -> bool {
    false
}

fn io(action: &str, path: &Path, error: &std::io::Error) -> Error {
    Error::new(
        "FIXTURE_IO",
        format!("Cannot {action} fixture files: {error}"),
    )
    .details(serde_json::json!({"path":path}))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clones_are_independent_copies() {
        let base = tempfile::tempdir().unwrap();
        let source = base.path().join("source");
        fs::create_dir_all(source.join("nested")).unwrap();
        fs::write(source.join("nested/a.txt"), "acme").unwrap();
        let first = base.path().join("first");
        let second = base.path().join("second");
        let method = clone_tree(&source, &first).unwrap();
        clone_tree(&source, &second).unwrap();
        if cfg!(target_os = "macos") {
            assert_eq!(
                method, "clonefile",
                "APFS temporary directories clone without copying data"
            );
        }
        fs::write(first.join("nested/a.txt"), "changed").unwrap();
        assert_eq!(
            fs::read_to_string(second.join("nested/a.txt")).unwrap(),
            "acme"
        );
        assert_eq!(
            fs::read_to_string(source.join("nested/a.txt")).unwrap(),
            "acme"
        );
    }
}
