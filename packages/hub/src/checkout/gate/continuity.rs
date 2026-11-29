//! Repository names may change. A renamed repository is the one whose source
//! entry or Git common folder is at a recorded path, or, for a workspace of one
//! repository, whose Git metadata registers this workspace's worktree entry.
//! Hub does not search.
use super::{
    BTreeMap, BTreeSet, BranchSource, Error, Path, Receipt, Result, Value, entry, report, storage,
};

pub(super) fn reconcile(receipt: &Receipt, value: &Value) -> Result<Receipt> {
    let observed = report(value)?;
    if observed.repositories.iter().collect::<BTreeSet<_>>()
        == receipt.repositories.iter().collect::<BTreeSet<_>>()
    {
        let mut refreshed = receipt.clone();
        refreshed.report = value.clone();
        return Ok(refreshed);
    }
    let changed = || {
        Error::new(
            "gate_changed",
            "Gate repository names changed and their sources are not at recorded paths; preserve the checkout and inspect its Gate binding",
        )
    };
    if observed.repositories.len() != receipt.repositories.len()
        || receipt.branch_sources.len() != receipt.repositories.len()
    {
        return Err(changed());
    }
    let git = super::super::git::process::Git::installed()?;
    let mut remaining = receipt.branch_sources.clone();
    let mut sources = BTreeMap::new();
    for id in &observed.repositories {
        let path = entry(&observed.repository_details, id, "source_entry")?;
        let current_entry = storage::binding(&path)?;
        let common = git.text(
            &path,
            &["rev-parse", "--path-format=absolute", "--git-common-dir"],
        )?;
        let current_common = storage::binding(Path::new(&common))?;
        let registered = receipt.branch_sources.len() == 1
            && entry(&observed.repository_details, id, "worktree_entry")
                .is_ok_and(|worktree| registers(&current_common.path, &worktree));
        let matches: Vec<_> = remaining
            .iter()
            .filter(|(_, saved)| {
                registered
                    || saved.entry.path == current_entry.path
                    || saved.common.path == current_common.path
            })
            .map(|(old, _)| old.clone())
            .collect();
        if matches.len() != 1 {
            return Err(changed());
        }
        let saved = remaining.remove(&matches[0]).expect("matched source");
        sources.insert(
            id.clone(),
            BranchSource {
                entry: current_entry,
                common: current_common,
                created: saved.created,
            },
        );
    }
    let mut refreshed = receipt.clone();
    refreshed.repositories = observed.repositories;
    refreshed.branch_sources = sources;
    refreshed.report = value.clone();
    Ok(refreshed)
}

/// Whether the Git metadata at `common` registers the linked worktree at
/// `worktree`: one of its `worktrees/*/gitdir` files names `worktree/.git`.
fn registers(common: &Path, worktree: &Path) -> bool {
    let expected = storage::join_relative(Path::new("/"), &worktree.join(".git"));
    std::fs::read_dir(common.join("worktrees"))
        .into_iter()
        .flatten()
        .flatten()
        .any(|administration| {
            let administration = administration.path();
            std::fs::read_to_string(administration.join("gitdir")).is_ok_and(|text| {
                let recorded = administration.join(text.trim_end_matches('\n'));
                storage::join_relative(Path::new("/"), &recorded) == expected
            })
        })
}
