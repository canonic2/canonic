//! Native APFS clones of one copy match through `clonefile(2)`, which clones a
//! whole directory tree in one kernel call instead of one call per file.
#![expect(
    unsafe_code,
    reason = "clonefile has no safe binding; both paths are terminated and outlive the call"
)]

use nix::libc;
use std::{ffi::CString, os::unix::ffi::OsStrExt, path::Path};

/// `CLONE_NOFOLLOW` from `<sys/clonefile.h>`: a matched symlink is cloned as
/// the link itself. Links inside a cloned directory are never followed.
const CLONE_NOFOLLOW: u32 = 0x0001;
/// `CLONE_ACL`: copies the source's access control lists, as `cp -p` does;
/// without it a clone only inherits the target folder's. A kernel that does
/// not know the flag refuses the call, and the `cp` fallback keeps the ACLs.
const CLONE_ACL: u32 = 0x0004;

/// Clones `source` to the absent `target`. A failure can leave a partial
/// target, which the caller deletes before falling back to `cp`.
pub(super) fn clone(source: &Path, target: &Path) -> std::io::Result<()> {
    let terminated = |path: &Path| {
        CString::new(path.as_os_str().as_bytes())
            .map_err(|_| std::io::Error::new(std::io::ErrorKind::InvalidInput, "path contains NUL"))
    };
    let (source, target) = (terminated(source)?, terminated(target)?);
    let flags = CLONE_NOFOLLOW | CLONE_ACL;
    // SAFETY: both NUL-terminated paths outlive the call, which only reads them.
    if unsafe { libc::clonefile(source.as_ptr(), target.as_ptr(), flags) } == 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, process::Command};

    /// The ACL entries `ls -le` prints for one path, such as `0: group:everyone allow read`.
    fn acl(path: &Path) -> Vec<String> {
        let output = Command::new("/bin/ls")
            .arg("-led")
            .arg(path)
            .output()
            .unwrap();
        assert!(output.status.success());
        String::from_utf8(output.stdout)
            .unwrap()
            .lines()
            .skip(1)
            .map(|line| line.trim().to_owned())
            .collect()
    }

    fn allow(path: &Path, entry: &str) {
        let status = Command::new("/bin/chmod")
            .args(["+a", entry])
            .arg(path)
            .status()
            .unwrap();
        assert!(status.success());
    }

    #[test]
    fn clones_keep_the_matched_entrys_own_acl() {
        let temp = assert_fs::TempDir::new().unwrap();
        let source = temp.path().join("deps");
        fs::create_dir_all(source.join("nested")).unwrap();
        fs::write(source.join("nested/index.js"), "module").unwrap();
        fs::write(temp.path().join(".env"), "TOKEN=acme").unwrap();
        allow(&source.join("nested"), "everyone allow list");
        allow(&source.join("nested/index.js"), "everyone allow read");
        allow(&temp.path().join(".env"), "everyone allow read");
        assert_ne!(acl(&source.join("nested/index.js")), [] as [String; 0]);

        allow(&source, "everyone allow search");
        let tree = temp.path().join("tree");
        clone(&source, &tree).unwrap();
        let file = temp.path().join("env-copy");
        clone(&temp.path().join(".env"), &file).unwrap();
        // CLONE_ACL copies the ACL of the cloned entry itself: a matched file
        // or the root of a matched folder. Entries inside a cloned folder
        // only inherit the target folder's ACLs.
        assert_eq!(acl(&tree), acl(&source));
        assert_eq!(acl(&file), acl(&temp.path().join(".env")));
    }
}
