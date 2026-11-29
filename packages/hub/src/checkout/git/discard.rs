//! Content-bound consent for disposal of a managed Git checkout.

use super::{Error, Git, Intent, Receipt, Result, fs, removal_check, status_entries};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeSet,
    io::Read,
    path::{Component, Path},
};

const MAX_FILE_BYTES: u64 = 64 * 1024 * 1024;
const MAX_TOTAL_BYTES: u64 = 256 * 1024 * 1024;

fn finish(hash: Sha256) -> String {
    use std::fmt::Write;
    hash.finalize()
        .iter()
        .fold(String::new(), |mut text, byte| {
            write!(text, "{byte:02x}").expect("writing to a string");
            text
        })
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Evidence {
    pub(crate) digest: String,
    pub(crate) count: usize,
    pub(crate) examples: Vec<Value>,
}

pub(crate) fn evidence(intent: &Intent, receipt: &Receipt) -> Result<Evidence> {
    let check = removal_check(intent, receipt)?;
    let mut hash = Sha256::new();
    let mut examples = Vec::new();
    let mut count = 0;
    if !check.missing {
        let git = Git::for_intent(intent);
        let root = &receipt.directory.path;
        // Git bounds each output. Index entries bind staged bytes even when
        // the working file has been changed back to HEAD or is conflicted.
        let bytes = git.run(root, &["ls-files", "--stage", "-z"])?;
        hash.update((bytes.len() as u64).to_le_bytes());
        hash.update(bytes);
        let status = git.run(
            root,
            &["status", "--porcelain=v1", "-z", "--untracked-files=all"],
        )?;
        hash.update(&status);
        let entries =
            status_entries(&status).map_err(|e| Error::new("git_status", e.to_string()))?;
        count = entries.len();
        let mut paths = BTreeSet::new();
        for path in git
            .run(root, &["ls-files", "-z"])?
            .split(|byte| *byte == 0)
            .filter(|path| !path.is_empty())
        {
            paths.insert(
                std::str::from_utf8(path)
                    .map_err(|_| Error::new("git_encoding", "non-UTF-8 tracked path"))?
                    .to_owned(),
            );
        }
        for entry in entries {
            if examples.len() < 64 {
                examples.push(json!({"path":entry.path,"status":entry.code}));
            }
            paths.insert(entry.path);
        }
        hash_paths(root, paths, &mut hash, false)?;
    }
    Ok(Evidence {
        digest: finish(hash),
        count,
        examples,
    })
}

pub(crate) fn remove(intent: &Intent, receipt: &Receipt, discard: bool) -> Result<()> {
    if !discard {
        return super::remove(intent, receipt);
    }
    let check = removal_check(intent, receipt)?;
    if check.locked {
        return Err(Error::new(
            "checkout_locked",
            "Git reports the worktree as locked",
        ));
    }
    if check.missing {
        return super::remove(intent, receipt);
    }
    let path = receipt
        .directory
        .path
        .to_str()
        .ok_or_else(|| Error::new("git_path", "checkout path is not UTF-8"))?;
    Git::for_intent(intent).run(
        &receipt.common.path,
        &["worktree", "remove", "--force", "--", path],
    )?;
    Ok(())
}

fn verify_parents(root: &Path, relative: &str) -> Result<()> {
    let path = Path::new(relative);
    let mut parent = root.to_owned();
    for component in path.parent().into_iter().flat_map(Path::components) {
        if !matches!(component, Component::Normal(_)) {
            return Err(Error::new("git_path", "discard path escapes the checkout"));
        }
        parent.push(component);
        let metadata = match fs::symlink_metadata(&parent) {
            Ok(value) => value,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(error.into()),
        };
        if !metadata.is_dir() {
            return Err(Error::new(
                "checkout_changed",
                "discard path has a replaced or symlinked parent",
            ));
        }
    }
    Ok(())
}

pub(crate) fn directory_evidence(root: &Path) -> Result<Evidence> {
    let mut paths = BTreeSet::new();
    let mut pending = vec![root.to_owned()];
    while let Some(directory) = pending.pop() {
        for entry in fs::read_dir(directory)? {
            let entry = entry?;
            let relative = entry
                .path()
                .strip_prefix(root)
                .map_err(|_| Error::new("checkout_changed", "discard path escaped checkout"))?
                .to_str()
                .ok_or_else(|| Error::new("git_path", "non-UTF-8 discard path"))?
                .to_owned();
            if entry.file_type()?.is_dir() {
                pending.push(entry.path());
            }
            paths.insert(relative);
            if paths.len() > 65_536 {
                return Err(Error::new(
                    "checkout_inventory_limit",
                    "discard inventory exceeds 65536 paths",
                ));
            }
        }
    }
    let count = paths.len();
    let examples = paths
        .iter()
        .take(64)
        .map(|path| json!({"path":path,"status":"??"}))
        .collect();
    let mut hash = Sha256::new();
    hash_paths(root, paths, &mut hash, true)?;
    Ok(Evidence {
        digest: finish(hash),
        count,
        examples,
    })
}

fn hash_paths(
    root: &Path,
    paths: BTreeSet<String>,
    hash: &mut Sha256,
    recursive_inventory: bool,
) -> Result<()> {
    if paths.len() > 65_536 {
        return Err(Error::new(
            "checkout_inventory_limit",
            "discard inventory exceeds 65536 paths",
        ));
    }
    let mut total = 0;
    for relative in paths {
        let path = root.join(&relative);
        verify_parents(root, &relative)?;
        hash.update((relative.len() as u64).to_le_bytes());
        hash.update(relative.as_bytes());
        let metadata = match fs::symlink_metadata(&path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                hash.update(b"absent");
                continue;
            }
            Err(error) => return Err(error.into()),
        };
        // Git can collapse nested repositories and gitlinks to one path.
        // Only directory_evidence has inventoried directory descendants.
        if metadata.is_dir() && !recursive_inventory {
            return Err(Error::new(
                "checkout_inventory_type",
                format!(
                    "discard evidence cannot capture directory {relative:?}; checkout preserved; move it out before previewing again"
                ),
            ));
        }
        hash.update(if metadata.file_type().is_symlink() {
            b"link".as_slice()
        } else if metadata.is_dir() {
            b"directory".as_slice()
        } else {
            b"file".as_slice()
        });
        let bytes = if metadata.file_type().is_symlink() {
            fs::read_link(&path)?
                .as_os_str()
                .as_encoded_bytes()
                .to_vec()
        } else if metadata.is_dir() {
            Vec::new()
        } else if metadata.is_file() {
            if metadata.len() > MAX_FILE_BYTES || total + metadata.len() > MAX_TOTAL_BYTES {
                return Err(Error::new(
                    "checkout_inventory_limit",
                    "checkout content exceeds discard confirmation bounds; move large files out and preview again",
                ));
            }
            let mut bytes = Vec::new();
            fs::File::open(&path)?
                .take(MAX_FILE_BYTES + 1)
                .read_to_end(&mut bytes)?;
            if bytes.len() as u64 > MAX_FILE_BYTES {
                return Err(Error::new(
                    "checkout_inventory_limit",
                    "checkout file grew beyond discard confirmation bounds",
                ));
            }
            bytes
        } else {
            return Err(Error::new(
                "checkout_inventory_type",
                "unsupported checkout file type; checkout preserved",
            ));
        };
        total += bytes.len() as u64;
        if total > MAX_TOTAL_BYTES {
            return Err(Error::new(
                "checkout_inventory_limit",
                "discard content exceeds confirmation bounds",
            ));
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            hash.update(metadata.permissions().mode().to_le_bytes());
        }
        hash.update((bytes.len() as u64).to_le_bytes());
        hash.update(bytes);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::checkout::git::tests::{Fixture, git};

    #[test]
    fn discard_evidence_refuses_collapsed_nested_repositories() {
        let fixture = Fixture::new();
        let (intent, receipt) = fixture.create("alpha");
        let nested = intent.destination.join("nested");
        fs::create_dir(&nested).unwrap();
        git(&nested, &["init", "-b", "main"]);
        fs::write(nested.join("draft"), "valuable work\n").unwrap();
        let status = git(
            &intent.destination,
            &["status", "--porcelain=v1", "--untracked-files=all"],
        );
        assert_eq!(status, "?? nested/");
        assert_eq!(
            evidence(&intent, &receipt).unwrap_err().code,
            "checkout_inventory_type"
        );
        fs::write(nested.join("draft"), "new work\n").unwrap();
        assert_eq!(
            evidence(&intent, &receipt).unwrap_err().code,
            "checkout_inventory_type"
        );
        assert_eq!(
            fs::read_to_string(nested.join("draft")).unwrap(),
            "new work\n"
        );
    }

    #[test]
    fn discard_evidence_refuses_tracked_submodule_directories() {
        let fixture = Fixture::new();
        let (intent, receipt) = fixture.create("alpha");
        let nested = intent.destination.join("nested");
        fs::create_dir(&nested).unwrap();
        git(&nested, &["init", "-b", "main"]);
        fs::write(nested.join("tracked"), "committed\n").unwrap();
        git(&nested, &["add", "tracked"]);
        git(&nested, &["commit", "-m", "nested fixture"]);
        let commit = git(&nested, &["rev-parse", "HEAD"]);
        git(
            &intent.destination,
            &[
                "update-index",
                "--add",
                "--cacheinfo",
                "160000",
                &commit,
                "nested",
            ],
        );
        git(&intent.destination, &["commit", "-m", "gitlink fixture"]);
        assert_eq!(git(&intent.destination, &["status", "--porcelain=v1"]), "");
        // Even a clean gitlink is a directory in ls-files; it must not receive
        // a content-free confirmation digest.
        assert_eq!(
            evidence(&intent, &receipt).unwrap_err().code,
            "checkout_inventory_type"
        );
        fs::write(nested.join("tracked"), "unconfirmed edit\n").unwrap();
        assert_eq!(
            evidence(&intent, &receipt).unwrap_err().code,
            "checkout_inventory_type"
        );
        assert!(nested.join("tracked").exists());
    }

    #[test]
    fn discard_evidence_for_preparation_directories_binds_nested_contents() {
        let root = assert_fs::TempDir::new().unwrap();
        fs::create_dir(root.join("nested")).unwrap();
        fs::write(root.join("nested/draft"), "before\n").unwrap();
        let before = directory_evidence(root.path()).unwrap();
        fs::write(root.join("nested/draft"), "after\n").unwrap();
        let edited = directory_evidence(root.path()).unwrap();
        assert_ne!(before.digest, edited.digest);
        fs::write(root.join("nested/new"), "new work\n").unwrap();
        assert_ne!(
            edited.digest,
            directory_evidence(root.path()).unwrap().digest
        );
    }

    #[test]
    fn discard_evidence_binds_hidden_work_and_refuses_large_files_and_locks() {
        let fixture = Fixture::new();
        let (intent, receipt) = fixture.create("alpha");
        let before = evidence(&intent, &receipt).unwrap();
        git(
            &intent.destination,
            &["update-index", "--assume-unchanged", "tracked"],
        );
        fs::write(intent.destination.join("tracked"), "hidden edit\n").unwrap();
        assert_ne!(evidence(&intent, &receipt).unwrap().digest, before.digest);
        git(
            &intent.source.path,
            &["worktree", "lock", intent.destination.to_str().unwrap()],
        );
        assert_eq!(
            remove(&intent, &receipt, true).unwrap_err().code,
            "checkout_locked"
        );
        assert!(intent.destination.exists());
        let file = fs::File::create(intent.destination.join("large draft")).unwrap();
        file.set_len(MAX_FILE_BYTES + 1).unwrap();
        assert_eq!(
            evidence(&intent, &receipt).unwrap_err().code,
            "checkout_inventory_limit"
        );
        assert!(intent.destination.join("tracked").exists());
    }
}
