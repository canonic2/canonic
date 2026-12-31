//! Read-only evidence about Git worktrees used for agent sessions.
//! The host owns the worktree identity, coordination and removal decision.
pub mod branch;
pub mod checkpoint;
pub mod fetch;
pub mod review;

use std::{fs, io, path::Path};

/// Git operation indicated by a worktree's own administrative state.
/// Several markers can coexist. For example, a paused rebase can include
/// a cherry-pick. The probe reports the rebase in that case.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum Operation {
    Rebase,
    /// The apply backend is shared by rebase and `git am`.
    Apply,
    Merge,
    CherryPick,
    Revert,
    Sequence,
    Bisect,
    /// A HEAD or index writer may still be active.
    Write,
}

const MARKERS: &[(&str, Operation)] = &[
    ("rebase-merge", Operation::Rebase),
    ("rebase-apply", Operation::Apply),
    ("MERGE_HEAD", Operation::Merge),
    ("MERGE_AUTOSTASH", Operation::Merge),
    ("CHERRY_PICK_HEAD", Operation::CherryPick),
    ("REVERT_HEAD", Operation::Revert),
    ("sequencer", Operation::Sequence),
    ("BISECT_START", Operation::Bisect),
    ("BISECT_LOG", Operation::Bisect),
    ("HEAD.lock", Operation::Write),
    ("index.lock", Operation::Write),
];

/// Inspect a verified per-worktree Git directory, such as the absolute
/// directory reported by `git rev-parse --absolute-git-dir`. Pass the
/// worktree's own directory even if its checkout is missing. A clean
/// status can coexist with a saved autostash.
///
/// This reads only marker metadata and treats even a dangling marker as
/// evidence. The observation takes no lock and grants no deletion authority.
///
/// # Errors
/// Fails on an absent or linked directory or an unreadable probe.
pub fn operation(administration: &Path) -> io::Result<Option<Operation>> {
    let check_directory = || {
        if fs::symlink_metadata(administration)?.is_dir() {
            Ok(())
        } else {
            Err(io::Error::from(io::ErrorKind::NotADirectory))
        }
    };
    check_directory()?;
    for &(marker, operation) in MARKERS {
        match fs::symlink_metadata(administration.join(marker)) {
            Ok(_) => return Ok(Some(operation)),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
    }
    // A concurrent removal can also make every individual probe miss.
    check_directory()?;
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::{Operation, fs, operation};

    #[test]
    fn worktree_markers_distinguish_operations_from_completed_history() {
        let root = tempfile::tempdir().expect("private directory");
        let dir = root.path().join("admin");
        assert!(operation(&dir).is_err());
        fs::create_dir(&dir).expect("administration");
        for name in ["HEAD", "ORIG_HEAD", "FETCH_HEAD", "index", "COMMIT_EDITMSG"] {
            fs::write(dir.join(name), "finished").expect("ordinary history");
        }
        assert_eq!(operation(&dir).expect("idle"), None);
        for (name, expected) in [
            ("MERGE_AUTOSTASH", Operation::Merge),
            ("MERGE_HEAD", Operation::Merge),
            ("CHERRY_PICK_HEAD", Operation::CherryPick),
            ("REVERT_HEAD", Operation::Revert),
            ("BISECT_LOG", Operation::Bisect),
            ("BISECT_START", Operation::Bisect),
            ("index.lock", Operation::Write),
            ("HEAD.lock", Operation::Write),
        ] {
            let path = dir.join(name);
            fs::write(&path, "private").expect("marker");
            assert_eq!(operation(&dir).expect("operation"), Some(expected));
            fs::remove_file(path).expect("clear");
        }
        for (name, expected) in [
            ("sequencer", Operation::Sequence),
            ("rebase-apply", Operation::Apply),
            ("rebase-merge", Operation::Rebase),
        ] {
            fs::create_dir(dir.join(name)).expect("paused operation");
            assert_eq!(operation(&dir).expect("operation"), Some(expected));
        }
    }

    #[cfg(unix)]
    #[test]
    fn worktree_links_cannot_hide_activity_or_redirect_the_probe() {
        use std::os::unix::fs::symlink;

        let root = tempfile::tempdir().expect("private directory");
        let dir = root.path();
        symlink("unavailable", dir.join("MERGE_AUTOSTASH")).expect("broken link");
        assert_eq!(operation(dir).expect("marker"), Some(Operation::Merge));
        symlink(dir, dir.join("redirect")).expect("link to directory");
        assert!(operation(&dir.join("redirect")).is_err());
    }
}
