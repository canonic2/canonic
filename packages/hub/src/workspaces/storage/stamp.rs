//! Reuse of committed state within one process while nothing was committed.
//!
//! A reader replays the whole journal, so a command that reads state more
//! than once (selection, then the read after taking a workspace lock) would replay
//! it each time. Writers only append to the journal or atomically replace
//! files, so when the data root, the format record and every journal and
//! snapshot name have the same device, inode, size and change times as when a state was
//! read, that state is still the committed one. A different stamp, a missing
//! file or any stat error reads again. The root's mode is part of the stamp,
//! so the private-permission check a read makes still applies.

use super::Registry;
use std::{
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    sync::Mutex,
};

/// The files whose metadata identifies committed state, under the data root.
/// The registry snapshots are included so a replaced or damaged snapshot is
/// read, and refused, again.
const FILES: [&str; 3] = ["format.json", "journal.jsonl", "registry.json"];

#[derive(Clone, PartialEq, Eq, Debug)]
struct File {
    device: u64,
    inode: u64,
    size: u64,
    modified: (i64, i64),
    changed: (i64, i64),
}

/// The data root's and state files' metadata at one moment.
#[derive(Clone, PartialEq, Eq, Debug)]
pub(crate) struct Stamp {
    /// Device, inode and mode, so a replaced or reopened root reads again.
    root: (u64, u64, u32),
    files: Vec<Option<File>>,
}

static LAST: Mutex<Option<(PathBuf, Stamp, Registry)>> = Mutex::new(None);

/// The file's metadata, or `None` when it is absent; other errors fail.
fn file(path: &Path) -> std::io::Result<Option<File>> {
    match std::fs::symlink_metadata(path) {
        Ok(metadata) => Ok(Some(File {
            device: metadata.dev(),
            inode: metadata.ino(),
            size: metadata.size(),
            modified: (metadata.mtime(), metadata.mtime_nsec()),
            changed: (metadata.ctime(), metadata.ctime_nsec()),
        })),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

/// The stamp of the data root at `path`, or `None` when it cannot be taken.
pub(crate) fn of(path: &Path) -> Option<Stamp> {
    let root = std::fs::symlink_metadata(path).ok()?;
    if !root.is_dir() {
        return None;
    }
    let mut files = vec![None; FILES.len()];
    for (slot, name) in files.iter_mut().zip(FILES) {
        *slot = file(&path.join(name)).ok()?;
    }
    // Without a format record there is no committed state to reuse.
    files[0].as_ref()?;
    if let Ok(format) = super::format_at(path) {
        let (registry, journal) = format.files().ok()?;
        for name in [registry, journal] {
            files.push(file(&super::state_path(path, name).ok()?).ok()?);
        }
    }
    Some(Stamp {
        root: (root.dev(), root.ino(), root.mode()),
        files,
    })
}

/// The state last read from `path`, when it was read at `stamp`.
pub(super) fn cached(path: &Path, stamp: &Stamp) -> Option<Registry> {
    let last = LAST.lock().ok()?;
    last.as_ref()
        .filter(|(root, read, _)| root == path && read == stamp)
        .map(|(_, _, state)| state.clone())
}

/// Keeps `state`, read from `path` while its stamp stayed `stamp`.
pub(super) fn remember(path: &Path, stamp: Stamp, state: &Registry) {
    if let Ok(mut last) = LAST.lock() {
        *last = Some((path.to_owned(), stamp, state.clone()));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_stamp_changes_when_a_state_file_grows_or_is_replaced() {
        let root = tempfile::tempdir().unwrap();
        assert_eq!(of(root.path()), None, "no format record, nothing to reuse");
        std::fs::write(root.path().join("format.json"), "{}").unwrap();
        std::fs::write(root.path().join("journal.jsonl"), "a\n").unwrap();
        let first = of(root.path()).unwrap();
        assert_eq!(of(root.path()), Some(first.clone()));
        // An appended entry changes the journal's size.
        let mut journal = std::fs::OpenOptions::new()
            .append(true)
            .open(root.path().join("journal.jsonl"))
            .unwrap();
        std::io::Write::write_all(&mut journal, b"b\n").unwrap();
        let appended = of(root.path()).unwrap();
        assert_ne!(appended, first);
        // An atomic replacement with the same size changes the inode.
        let replacement = root.path().join("replacement");
        std::fs::write(&replacement, "a\nb\n").unwrap();
        std::fs::rename(&replacement, root.path().join("journal.jsonl")).unwrap();
        assert_ne!(of(root.path()).unwrap(), appended);
    }

    #[test]
    fn cached_state_is_returned_only_for_the_same_root_and_stamp() {
        let root = tempfile::tempdir().unwrap();
        std::fs::write(root.path().join("format.json"), "{}").unwrap();
        let stamp = of(root.path()).unwrap();
        remember(root.path(), stamp.clone(), &Registry::default());
        assert!(cached(root.path(), &stamp).is_some());
        assert!(cached(&root.path().join("other"), &stamp).is_none());
        std::fs::write(root.path().join("journal.jsonl"), "a\n").unwrap();
        assert!(cached(root.path(), &of(root.path()).unwrap()).is_none());
    }
}
