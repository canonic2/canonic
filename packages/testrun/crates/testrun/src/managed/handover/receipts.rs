//! Durable guards for requests carried across the manager fence.
use super::{Transfer, failure, installation, storage};
use crate::error::Result;
use std::{collections::BTreeSet, fs, path::Path};
use uuid::Uuid;

const DIRECTORY: &str = "manager-replay";

/// Archive an authority's settled request cache before fencing. A successor
/// can repeat the same write while reconciling the durable transfer.
pub(super) fn archive(root: &Path, transfer: &Transfer) -> Result<()> {
    if transfer.requests.is_empty() {
        return Ok(());
    }
    let directory = root.join(DIRECTORY);
    storage::directory(&directory)?;
    let path = directory.join(format!("{}.json", transfer.attempt));
    if let Some(existing) = storage::read::<Vec<String>>(&path)? {
        if existing == transfer.requests {
            return Ok(());
        }
        return Err(failure(
            "The archived request history differs from the transfer",
        ));
    }
    storage::write(&path, &transfer.requests)
}

/// The IPC inventory carries only this coordinator's request cache. Load the
/// committed generations once at startup so workers never poll their history.
pub(in crate::managed) fn read(root: &Path) -> Result<BTreeSet<String>> {
    let location = root.join(DIRECTORY);
    let failed = || failure("Cannot verify the committed manager request history");
    match fs::symlink_metadata(&location) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(BTreeSet::new()),
        Err(_) => return Err(failed()),
        Ok(_) => crate::artifacts::check_private_directory(&location)?,
    }
    let mut guards = BTreeSet::new();
    for entry in fs::read_dir(location).map_err(|_| failed())? {
        let path = entry.map_err(|_| failed())?.path();
        if path.extension().is_none_or(|ext| ext != "json")
            || path
                .file_stem()
                .and_then(|stem| stem.to_str())
                .is_none_or(|stem| Uuid::parse_str(stem).is_err())
        {
            continue;
        }
        let keys = storage::read::<Vec<String>>(&path)?.ok_or_else(failed)?;
        if keys.iter().any(|key| !installation::valid_digest(key)) {
            return Err(failed());
        }
        guards.extend(keys);
    }
    Ok(guards)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::managed::{
        clock::Awake,
        handover::{Authority, Coordinator, activate},
        host,
    };
    use std::time::Duration;

    #[test]
    fn committed_guards_survive_pending_and_active_successor_loss() {
        let workspace = tempfile::tempdir_in("/tmp").unwrap();
        let root = host::root(&workspace.path().join("manager")).unwrap();
        let _lease =
            canonic_supervisor_kit::endpoint::Lease::acquire(&root, Duration::ZERO).unwrap();
        let fresh = Coordinator::current(Uuid::new_v4().to_string()).unwrap();
        let mut gone = fresh.clone();
        gone.process.birth = gone.process.birth.wrapping_add(1);
        let digests = ["0".repeat(64), "1".repeat(64)];
        for (active, digest) in [false, true].into_iter().zip(&digests) {
            let mut existing = Authority::new(root.path(), gone.clone()).unwrap();
            existing.transfer = Some(Transfer {
                attempt: Uuid::new_v4(),
                successor: gone.clone(),
                owners: vec![],
                pool: None,
                requests: vec![digest.clone()],
                active,
                until: Awake::now().later(Duration::from_secs(10)),
            });
            existing.write(root.path()).unwrap();
            let replaced = activate(root.path(), &fresh, None).unwrap();
            assert!(replaced.transfer.is_none());
            replaced.write(root.path()).unwrap();
            assert!(read(root.path()).unwrap().contains(digest));
        }
        assert_eq!(read(root.path()).unwrap(), BTreeSet::from(digests));
    }
}
