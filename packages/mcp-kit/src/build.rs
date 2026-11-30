//! Build-time identity for retained MCP policy and immutable bundles.

use sha2::{Digest, Sha256};
use std::{fs, io, path::Path};

/// Hash the resident inputs in the declared order, watching them for Cargo.
///
/// Use paths relative to the package so identical checkouts produce identical
/// identities. Directory descendants are sorted by name and omit `tests` and
/// `tests.rs`. Each record binds the path and file contents with length
/// prefixes. Exclude the release version and the implementation sources that
/// are intended to change behind a retained frontend.
///
/// # Errors
///
/// Returns an I/O error for missing or unreadable inputs, symbolic links and
/// non-regular files.
pub fn resident_fingerprint(paths: &[&str]) -> io::Result<String> {
    let mut hash = Sha256::new();
    for path in paths {
        add(Path::new(path), &mut hash)?;
    }
    Ok(crate::content::hex(&hash.finalize()))
}

fn add(path: &Path, hash: &mut Sha256) -> io::Result<()> {
    println!("cargo:rerun-if-changed={}", path.display());
    let kind = fs::symlink_metadata(path)?.file_type();
    if kind.is_dir() {
        let mut entries = fs::read_dir(path)?.collect::<Result<Vec<_>, _>>()?;
        entries.sort_by_key(fs::DirEntry::file_name);
        for entry in entries {
            let name = entry.file_name();
            if name != "tests" && name != "tests.rs" {
                add(&entry.path(), hash)?;
            }
        }
    } else if kind.is_file() {
        let name = path.to_string_lossy();
        let bytes = fs::read(path)?;
        hash.update((name.len() as u64).to_be_bytes());
        hash.update(name.as_bytes());
        hash.update((bytes.len() as u64).to_be_bytes());
        hash.update(bytes);
    } else {
        return Err(io::Error::other(format!(
            "resident input must be a regular file or directory: {}",
            path.display()
        )));
    }
    Ok(())
}
