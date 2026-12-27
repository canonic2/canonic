//! Workspace coordination: Copied checkout paths during creation: frozen patterns, a bounded number of
//! matches, two registry checkpoints and recovery of an interrupted copy.

use crate::checkout::copy;
use crate::checkout::copy::{Copy, Outcome, Stopped};
use crate::workspaces::engine::{Engine, lock};
use crate::workspaces::model::{Attach, Error, Operation, Phase, Result, Workspace};
use std::{fs, path::Path};

/// The path a creating operation is copying now, among the distinct paths
/// this attempt copies. Shown by live operation views; never saved.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub(crate) struct Copying {
    /// Distinct paths finished in this attempt.
    pub(crate) done: usize,
    pub(crate) total: usize,
    pub(crate) path: String,
}

/// Clears an operation's live copy position however copying ends.
struct Position<'a> {
    engine: &'a Engine,
    operation: &'a str,
}

impl Position<'_> {
    fn set(&self, copying: Copying) {
        if let Ok(mut live) = lock(&self.engine.copying) {
            live.insert(self.operation.to_owned(), copying);
        }
    }
}

impl Drop for Position<'_> {
    fn drop(&mut self) {
        if let Ok(mut live) = lock(&self.engine.copying) {
            live.remove(self.operation);
        }
    }
}

/// Accepted copy patterns are valid, sorted and unique, as recipes produce them.
pub(crate) fn validate(patterns: &[String]) -> Result<()> {
    for pattern in patterns {
        if let Some(reason) = copy::patterns::invalid(pattern) {
            return Err(Error::new(
                "creation_arguments",
                format!("copy pattern {pattern:?} {reason}"),
            ));
        }
    }
    if !patterns.windows(2).all(|pair| pair[0] < pair[1]) {
        return Err(Error::new(
            "creation_arguments",
            "copy patterns must be sorted and unique",
        ));
    }
    Ok(())
}

fn present(path: &Path) -> Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error.into()),
    }
}

impl Engine {
    fn copy_cancelled(&self, operation: &str) -> Result<bool> {
        Ok(lock(&self.store)?.state.operations[operation].cancellation_requested)
    }

    fn copy_checkpoint(
        &self,
        operation: &Operation,
        workspace: &mut Workspace,
        copies: &[Copy],
    ) -> Result<()> {
        crate::interface::trace::count("copy.checkpoints", 1);
        #[cfg(test)]
        #[cfg(unix)]
        tests::CHECKPOINTS.with(|count| count.set(count.get() + 1));
        let mut store = lock(&self.store)?;
        store.update(|state| {
            let current = &state.operations[&operation.id];
            if current.generation_id != operation.generation_id
                || current.phase != Phase::EffectPending
            {
                return Err(Error::new(
                    "stale_generation",
                    "copy checkpoint no longer owns the operation",
                ));
            }
            let saved = state
                .workspaces
                .get_mut(&operation.workspace_id)
                .expect("workspace owner");
            saved.copies = Some(copies.to_vec());
            Ok(())
        })?;
        workspace.copies = Some(copies.to_vec());
        Ok(())
    }

    /// Copies the operation's frozen patterns from the source into the new
    /// checkout. Failed copies are reported per match and never fail creation.
    pub(crate) fn copy_paths(
        &self,
        operation: &Operation,
        workspace: &mut Workspace,
    ) -> Result<()> {
        let arguments = operation.attach();
        if arguments.copy.is_empty() {
            return Ok(());
        }
        // Removal reads the frozen list from these arguments, never from the workspace.
        let source = if let Some(selection) = &arguments.selection {
            selection.copy_source.path.clone()
        } else {
            match (&arguments.git, &arguments.gate) {
                (Some(intent), _) => intent.source.path.clone(),
                (None, Some(intent)) if intent.parent.is_some() => intent.source.path.clone(),
                _ => return Ok(()),
            }
        };
        let destination = workspace.checkout.path.clone();
        let _traced = crate::interface::trace::span("create.copy");
        // Two registry commits in all, whatever the number of matches: the
        // classified plan, then every outcome. A match's temporary name is
        // derived from the operation and its index, so recovery finds an
        // interrupted copy without a per-match record.
        let resumed = workspace.copies.is_some();
        let mut copies = if let Some(saved) = workspace.copies.clone() {
            saved
        } else {
            let mut copies = expand(&source, &arguments.copy);
            if let Some(selection) = &arguments.selection
                && let Err(error) = crate::workspaces::storage::verify(&selection.copy_source)
            {
                for copy in &mut copies {
                    fail(copy, format!("copy source changed: {error}"));
                }
            }
            classify(operation, &source, &destination, &mut copies);
            self.copy_checkpoint(operation, workspace, &copies)?;
            copies
        };
        if resumed
            && let Some(selection) = &arguments.selection
            && let Err(error) = crate::workspaces::storage::verify(&selection.copy_source)
        {
            for copy in &mut copies {
                if !copy.outcome.finished() {
                    fail(copy, format!("copy source changed: {error}"));
                }
            }
            self.copy_checkpoint(operation, workspace, &copies)?;
        }
        // A path several patterns match is copied once, for its first row.
        let earlier = first_rows(&copies);
        let unfinished = copies.iter().any(|copy| !copy.outcome.finished());
        let total = copies
            .iter()
            .zip(&earlier)
            .filter(|(copy, first)| first.is_none() && !copy.outcome.finished())
            .count();
        let position = Position {
            engine: self,
            operation: &operation.id,
        };
        let mut done = 0;
        for index in 0..copies.len() {
            if copies[index].outcome.finished() || earlier[index].is_some() {
                continue;
            }
            let path = copies[index].path.clone().expect("pending copy has a path");
            position.set(Copying {
                done,
                total,
                path: path.clone(),
            });
            done += 1;
            let temporary = copy::temporary(&path, &operation.id, index);
            if resumed && let Err(message) = recover(&destination, &temporary) {
                fail(&mut copies[index], message);
                continue;
            }
            if self.copy_cancelled(&operation.id)? {
                for (copy, earlier) in copies[index..].iter_mut().zip(&earlier[index..]) {
                    if !copy.outcome.finished() && earlier.is_none() {
                        copy.outcome = Outcome::Cancelled;
                    }
                }
                break;
            }
            match self.copy_one(operation, &source, &destination, &path, &temporary) {
                Ok(outcome) => copies[index].outcome = outcome,
                Err(message) => fail(&mut copies[index], message),
            }
        }
        drop(position);
        settle_repeats(&mut copies, &earlier, &destination, &operation.id, resumed);
        if unfinished {
            note_revisions(&mut copies, operation.attach(), &source);
            note_installs(&mut copies, &source, &destination);
            self.copy_checkpoint(operation, workspace, &copies)?;
        }
        Ok(())
    }

    /// Copies one match through its temporary path; a problem is its message.
    fn copy_one(
        &self,
        operation: &Operation,
        source: &Path,
        destination: &Path,
        path: &str,
        temporary: &str,
    ) -> std::result::Result<Outcome, String> {
        let target = destination.join(path);
        if !prepare(destination, path, &target)? {
            return Ok(Outcome::DestinationExists);
        }
        let staged = destination.join(temporary);
        let cancelled = || self.copy_cancelled(&operation.id).unwrap_or(true);
        match copy::copy(&source.join(path), &staged, &cancelled) {
            Ok(outcome) => place(&staged, &target, outcome),
            Err(Stopped::Cancelled) => Ok(Outcome::Cancelled),
            Err(Stopped::Failed(message)) => Err(message),
        }
    }
}

fn placed(copy: &Copy) -> bool {
    matches!(copy.outcome, Outcome::Cloned | Outcome::Copied)
}

/// Says on each copied path when its source has another commit checked out than
/// the one the workspace starts from, as output generated from the source's
/// files may not match the new checkout. A revision that cannot be read adds
/// nothing: copying never depends on it.
fn note_revisions(copies: &mut [Copy], arguments: &Attach, source: &Path) {
    if !copies.iter().any(placed) {
        return;
    }
    let differing = differing_revisions(arguments, source);
    if differing.is_empty() {
        return;
    }
    let message = crate::workspaces::model::one_line(
        &format!("may be stale: {}", differing.join("; ")),
        1024,
    );
    for copy in copies.iter_mut().filter(|copy| placed(copy)) {
        copy.message = Some(message.clone());
    }
}

/// Starts the note on a copied dependency folder that needs an install.
pub(crate) const INSTALL_NEEDED: &str = "install needed: ";

/// Says on each copied dependency folder when the new checkout's lockfile isn't
/// the source's, replacing the general note about its revision. Hub installs
/// nothing itself.
fn note_installs(copies: &mut [Copy], source: &Path, destination: &Path) {
    let paths = copies
        .iter()
        .filter(|copy| placed(copy))
        .filter_map(|copy| copy.path.as_deref());
    let outdated = copy::lockfiles::outdated(source, destination, paths);
    for copy in copies.iter_mut().filter(|copy| placed(copy)) {
        let lockfile = copy.path.as_deref().and_then(|path| outdated.get(path));
        if let Some(lockfile) = lockfile {
            copy.message = Some(crate::workspaces::model::one_line(
                &format!("{INSTALL_NEEDED}{lockfile} differs from the copy source"),
                1024,
            ));
        }
    }
}

/// One description for each repository whose commit in the copy source differs
/// from the workspace's starting commit.
fn differing_revisions(arguments: &Attach, source: &Path) -> Vec<String> {
    use crate::checkout::git::head_commit;
    let short = |commit: &str| commit.chars().take(12).collect::<String>();
    let differs = |repository: Option<&str>, from: &str, start: &str| {
        (from != start).then(|| {
            let of = repository.map_or_else(String::new, |id| format!(" of {id}"));
            format!(
                "copied from revision {}{of}, but this workspace starts from {}",
                short(from),
                short(start)
            )
        })
    };
    if let Some(intent) = &arguments.git {
        return head_commit(source)
            .ok()
            .and_then(|from| differs(None, &from, &intent.commit))
            .into_iter()
            .collect();
    }
    let Some(selection) = &arguments.selection else {
        return Vec::new();
    };
    let entries = crate::checkout::gate::reference_entries(source).unwrap_or_default();
    selection
        .bases
        .iter()
        .filter_map(|(id, base)| {
            let from = head_commit(entries.get(id)?).ok()?;
            differs(Some(id), &from, &base.commit)
        })
        .collect()
}

/// For each row, the earlier row with the same path, if any.
fn first_rows(copies: &[Copy]) -> Vec<Option<usize>> {
    let mut first = std::collections::BTreeMap::new();
    copies
        .iter()
        .enumerate()
        .map(|(index, copy)| {
            let first = *first.entry(copy.path.as_deref()?).or_insert(index);
            (first != index).then_some(first)
        })
        .collect()
}

/// Gives each unfinished later row of a shared path its first row's outcome.
/// A resumed row first deletes a copy an older Hub may have staged for it.
fn settle_repeats(
    copies: &mut [Copy],
    earlier: &[Option<usize>],
    destination: &Path,
    operation: &str,
    resumed: bool,
) {
    for (index, first) in earlier.iter().enumerate() {
        let Some(first) = *first else { continue };
        if copies[index].outcome.finished() {
            continue;
        }
        if resumed {
            let path = copies[index]
                .path
                .as_deref()
                .expect("a repeated row has a path");
            let temporary = copy::temporary(path, operation, index);
            if let Err(message) = recover(destination, &temporary) {
                fail(&mut copies[index], message);
                continue;
            }
        }
        let settled = (copies[first].outcome, copies[first].message.clone());
        (copies[index].outcome, copies[index].message) = settled;
    }
}

fn fail(copy: &mut Copy, message: impl Into<String>) {
    copy.outcome = Outcome::Failed;
    copy.message = Some(crate::workspaces::model::one_line(&message.into(), 1024));
}

/// Deletes an interrupted copy's temporary path before retrying it.
fn recover(destination: &Path, temporary: &str) -> std::result::Result<(), String> {
    match copy::discard_within(destination, temporary) {
        Ok(true) => Ok(()),
        // A replaced parent could redirect deletion outside the checkout.
        Ok(false) => Err(format!(
            "a parent folder of {temporary} was replaced by a symlink or file; nothing was deleted"
        )),
        Err(error) => Err(format!(
            "cannot delete the interrupted copy {temporary}: {error}"
        )),
    }
}

/// Each pattern's bounded matches; an expansion error records one failure.
fn expand(source: &Path, patterns: &[String]) -> Vec<Copy> {
    let mut copies = Vec::new();
    for pattern in patterns {
        match copy::expand(source, std::slice::from_ref(pattern)) {
            Ok(found) => copies.extend(found),
            Err(error) => {
                let mut copy = Copy {
                    pattern: pattern.clone(),
                    path: None,
                    outcome: Outcome::Failed,
                    message: None,
                };
                fail(&mut copy, format!("cannot list matches: {error}"));
                copies.push(copy);
            }
        }
    }
    copies
}

/// Readies the destination of one match: `false` when it already exists,
/// otherwise its parent folders exist inside the checkout without symlinks.
fn prepare(destination: &Path, path: &str, target: &Path) -> std::result::Result<bool, String> {
    if present(target).map_err(|error| error.message)? {
        return Ok(false);
    }
    if let Some((parent, _)) = path.rsplit_once('/') {
        no_symlinks(destination, Path::new(parent))?;
        fs::create_dir_all(destination.join(parent))
            .map_err(|error| format!("cannot create the destination parent: {error}"))?;
    }
    Ok(true)
}

/// Inspect every existing parent without following a redirected path.
fn no_symlinks(root: &Path, relative: &Path) -> std::result::Result<(), String> {
    let mut current = root.to_owned();
    for component in relative.components() {
        if !matches!(component, std::path::Component::Normal(_)) {
            return Err("destination parent is not a relative path".into());
        }
        current.push(component);
        match fs::symlink_metadata(&current) {
            Ok(metadata) if metadata.file_type().is_symlink() => {
                return Err("destination parent is a symbolic link".into());
            }
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(format!("cannot inspect destination parent: {error}")),
        }
    }
    Ok(())
}

/// Renames a finished copy into place, or deletes it when the destination
/// appeared meanwhile; nothing is ever overwritten.
fn place(staged: &Path, target: &Path, outcome: Outcome) -> std::result::Result<Outcome, String> {
    let placed = if present(target).map_err(|error| error.message)? {
        copy::discard(staged).map(|()| Outcome::DestinationExists)
    } else {
        #[cfg(test)]
        #[cfg(unix)]
        tests::BEFORE_PLACE.with(|hook| {
            if let Some(hook) = hook.borrow_mut().take() {
                hook();
            }
        });
        match copy::rename_noreplace(staged, target) {
            Ok(()) => Ok(outcome),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                copy::discard(staged).map(|()| Outcome::DestinationExists)
            }
            Err(error) => Err(error),
        }
    };
    placed.map_err(|error| {
        let _ = copy::discard(staged);
        format!("cannot place the copy: {error}")
    })
}

/// Marks matches the source does not ignore, and unsupported file kinds;
/// a path or classification error records `failed` for the matches it covers.
fn classify(operation: &Operation, source: &Path, destination: &Path, copies: &mut [Copy]) {
    // A path several patterns match is inspected and checked once, for its
    // first row; later rows stay pending and `settle_repeats` gives them that
    // row's outcome. Inspecting each row could give one path two outcomes if
    // the source changed between inspections.
    let earlier = first_rows(copies);
    let mut candidates = std::collections::BTreeSet::new();
    for (copy, earlier) in copies.iter_mut().zip(&earlier) {
        if copy.outcome.finished() || earlier.is_some() {
            continue;
        }
        let Some(path) = copy.path.clone() else {
            continue;
        };
        match fs::symlink_metadata(source.join(&path)) {
            Ok(metadata) => {
                let kind = metadata.file_type();
                if kind.is_file() || kind.is_dir() || kind.is_symlink() {
                    candidates.insert(path);
                } else {
                    copy.outcome = Outcome::UnsupportedKind;
                }
            }
            Err(error) => fail(copy, format!("cannot inspect the source: {error}")),
        }
    }
    if candidates.is_empty() {
        return;
    }
    let candidates: Vec<_> = candidates.into_iter().collect();
    let arguments = operation.attach();
    // Gate also names the repositories that own what the new checkout provides.
    let answers = if let Some(intent) = &arguments.git {
        let mut source_intent = intent.clone();
        source.clone_into(&mut source_intent.source.path);
        crate::checkout::git::ignored_paths(&source_intent, &candidates).and_then(|eligible| {
            let paths: Vec<_> = eligible.into_iter().collect();
            let eligible = if paths.is_empty() {
                std::collections::BTreeSet::new()
            } else {
                crate::checkout::git::destination_ignored_paths(intent, &paths)?
            };
            Ok((eligible, std::collections::BTreeMap::new()))
        })
    } else {
        crate::checkout::gate::ignored_paths(source, &candidates, source).and_then(
            |mut eligible| {
                // Gate refuses a whole batch for one absent path it cannot name,
                // so a path that can neither be copied nor is there stays out.
                let paths: Vec<_> = candidates
                    .iter()
                    .filter(|path| {
                        eligible.contains(*path)
                            || fs::symlink_metadata(destination.join(path)).is_ok()
                    })
                    .cloned()
                    .collect();
                let provided = crate::checkout::gate::explain_paths(destination, &paths, source)?;
                eligible.retain(|path| provided.eligible.contains(path));
                Ok((eligible, provided.owners))
            },
        )
    };
    for (copy, earlier) in copies.iter_mut().zip(&earlier) {
        if copy.outcome != Outcome::Pending || earlier.is_some() {
            continue;
        }
        let Some(path) = &copy.path else { continue };
        match &answers {
            Ok((eligible, _)) if eligible.contains(path) => {}
            // Nothing was copied yet, so whatever is there came with the checkout.
            Ok((_, owners)) => match fs::symlink_metadata(destination.join(path)) {
                Ok(metadata) => {
                    let message = provided(owners.get(path), metadata.is_dir());
                    copy.outcome = Outcome::DestinationExists;
                    copy.message = Some(crate::workspaces::model::one_line(&message, 1024));
                }
                Err(error)
                    if matches!(
                        error.kind(),
                        std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
                    ) =>
                {
                    copy.outcome = Outcome::NotIgnored;
                }
                Err(error) => fail(copy, format!("cannot inspect the destination: {error}")),
            },
            Err(error) => fail(
                copy,
                format!("cannot check whether Git ignores it: {}", error.message),
            ),
        }
    }
}

/// Says that the checkout itself supplies a listed path, and from which Gate
/// repositories.
fn provided(owners: Option<&Vec<String>>, directory: bool) -> String {
    let from = match owners.map(Vec::as_slice) {
        None | Some([]) => String::new(),
        Some([owner]) => format!(" from repository {owner}"),
        Some(owners) => format!(" from repositories {}", owners.join(", ")),
    };
    if directory {
        format!(
            "the checkout provides its committed files{from}; other files in the folder were not copied"
        )
    } else {
        format!("the checkout provides it{from}")
    }
}

#[cfg(test)]
#[cfg(unix)]
mod tests {
    use super::*;
    use crate::checkout::copy::MAX_MATCHES;
    use assert_fs::TempDir;

    thread_local! {
        pub(super) static CHECKPOINTS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
        pub(super) static BEFORE_PLACE: std::cell::RefCell<Option<Box<dyn FnOnce()>>> = const { std::cell::RefCell::new(None) };
    }

    #[cfg(unix)]
    #[test]
    fn exclusive_placement_moves_files_directories_and_symlinks() {
        use std::os::unix::fs::symlink;
        for kind in ["file", "directory", "symlink"] {
            let temp = TempDir::new().unwrap();
            let staged = temp.path().join(".hub-copy-op-0");
            let target = temp.path().join("destination");
            match kind {
                "file" => fs::write(&staged, "copied").unwrap(),
                "directory" => {
                    fs::create_dir(&staged).unwrap();
                    fs::write(staged.join("entry"), "copied").unwrap();
                }
                _ => symlink("link-target", &staged).unwrap(),
            }
            assert_eq!(
                place(&staged, &target, Outcome::Copied),
                Ok(Outcome::Copied),
                "{kind}"
            );
            assert!(fs::symlink_metadata(&staged).is_err());
            match kind {
                "file" => assert_eq!(fs::read_to_string(&target).unwrap(), "copied"),
                "directory" => {
                    assert_eq!(fs::read_to_string(target.join("entry")).unwrap(), "copied");
                }
                _ => assert_eq!(fs::read_link(&target).unwrap(), Path::new("link-target")),
            }
        }
    }

    #[cfg(unix)]
    #[test]
    fn placement_never_replaces_entries_created_after_the_absence_check() {
        use std::os::unix::fs::symlink;
        for kind in ["file", "symlink", "directory"] {
            let temp = TempDir::new().unwrap();
            let staged = temp.path().join(".hub-copy-op-0");
            let target = temp.path().join("destination");
            if kind == "directory" {
                fs::create_dir(&staged).unwrap();
                fs::write(staged.join("copied"), "copied").unwrap();
            } else {
                fs::write(&staged, "copied").unwrap();
            }
            assert!(prepare(temp.path(), "destination", &target).unwrap());
            let appearing = target.clone();
            BEFORE_PLACE.with(|hook| {
                hook.replace(Some(Box::new(move || {
                    assert!(fs::symlink_metadata(&appearing).is_err());
                    match kind {
                        "file" => fs::write(&appearing, "concurrent work").unwrap(),
                        "symlink" => symlink("untouched-target", &appearing).unwrap(),
                        _ => fs::create_dir(&appearing).unwrap(),
                    }
                })));
            });
            assert_eq!(
                place(&staged, &target, Outcome::Copied),
                Ok(Outcome::DestinationExists),
                "{kind}"
            );
            assert!(!staged.exists());
            match kind {
                "file" => assert_eq!(fs::read_to_string(&target).unwrap(), "concurrent work"),
                "symlink" => assert_eq!(
                    fs::read_link(&target).unwrap(),
                    Path::new("untouched-target")
                ),
                _ => assert_eq!(fs::read_dir(&target).unwrap().count(), 0),
            }
        }
    }

    #[test]
    fn creation_bounds_matches_and_commits_twice_however_many_it_copies() {
        use canonic_hub_checkout::test_support::Fixture;
        let f = Fixture::new();
        fs::write(f.source.join(".gitignore"), ".env\ndeps/\ncache-*\n").unwrap();
        canonic_hub_checkout::test_support::git(&f.source, &["add", ".gitignore"]);
        canonic_hub_checkout::test_support::git(&f.source, &["commit", "-m", "Ignore caches"]);
        for index in 0..MAX_MATCHES + 4 {
            fs::write(f.source.join(format!("cache-{index:03}")), "cached").unwrap();
        }
        fs::create_dir_all(f.source.join("deps/left")).unwrap();
        fs::write(f.source.join("deps/left/lib"), "dependency").unwrap();
        let engine =
            std::sync::Arc::new(crate::workspaces::engine::Engine::open(&f.path("state")).unwrap());
        let (op, _) = engine
            .reserve_git_with_content(
                "alpha".into(),
                &f.source,
                &f.path("alpha"),
                "alpha",
                true,
                None,
                &crate::workspaces::model::id().unwrap(),
                None,
                vec!["cache-*".into(), "deps/*".into()],
            )
            .unwrap();
        CHECKPOINTS.with(|count| count.set(0));
        engine.work(&op.id, &op.generation_id, true).unwrap();
        assert_eq!(CHECKPOINTS.with(std::cell::Cell::get), 2);
        let workspace = lock(&engine.store).unwrap().state.workspaces[&op.workspace_id].clone();
        let copies = workspace.copies.unwrap();
        let cached: Vec<_> = copies.iter().filter(|c| c.pattern == "cache-*").collect();
        assert_eq!(
            cached
                .iter()
                .filter(|copy| matches!(copy.outcome, Outcome::Cloned | Outcome::Copied))
                .count(),
            MAX_MATCHES
        );
        assert!(
            cached
                .iter()
                .filter(|copy| copy.outcome == Outcome::Failed)
                .all(|copy| copy
                    .message
                    .as_deref()
                    .is_some_and(|m| m.contains("narrow"))),
        );
        assert_eq!(cached.len(), MAX_MATCHES + 1);
        assert_eq!(cached.last().unwrap().path, None);
        assert_eq!(cached.last().unwrap().outcome, Outcome::Failed);
        // Each pattern has its own allowance; overflow does not starve the next one.
        let deps: Vec<_> = copies.iter().filter(|c| c.pattern == "deps/*").collect();
        assert_eq!(deps.len(), 1);
        assert!(matches!(deps[0].outcome, Outcome::Cloned | Outcome::Copied));
        assert_eq!(copies.len(), MAX_MATCHES + 2);
        assert!(f.path("alpha").join("deps/left/lib").exists());
    }

    /// Reserves `alpha` copying `deps/*` and `deps/left`, which both match
    /// `deps/left`, from a source holding `deps/left` and `deps/right`.
    fn overlapping_patterns(
        f: &canonic_hub_checkout::test_support::Fixture,
    ) -> (std::sync::Arc<Engine>, Operation) {
        for folder in ["deps/left", "deps/right"] {
            fs::create_dir_all(f.source.join(folder)).unwrap();
            fs::write(f.source.join(folder).join("lib"), "dependency").unwrap();
        }
        let engine = std::sync::Arc::new(Engine::open(&f.path("state")).unwrap());
        let (op, _) = engine
            .reserve_git_with_content(
                "alpha".into(),
                &f.source,
                &f.path("alpha"),
                "alpha",
                true,
                None,
                &crate::workspaces::model::id().unwrap(),
                None,
                vec!["deps/*".into(), "deps/left".into()],
            )
            .unwrap();
        (engine, op)
    }

    #[test]
    fn a_path_several_patterns_match_is_copied_once_and_reported_for_each() {
        let f = canonic_hub_checkout::test_support::Fixture::new();
        let (engine, op) = overlapping_patterns(&f);
        let total = std::rc::Rc::new(std::cell::RefCell::new(None));
        let observed = std::rc::Rc::clone(&total);
        let watched = std::sync::Arc::clone(&engine);
        let operation = op.id.clone();
        BEFORE_PLACE.with(|hook| {
            *hook.borrow_mut() = Some(Box::new(move || {
                *observed.borrow_mut() = Some(
                    watched
                        .dispatch(crate::workspaces::model::Action::OperationProgress {
                            operation: operation.clone(),
                        })
                        .unwrap()["copying"]["total"]
                        .clone(),
                );
            }));
        });
        engine.work(&op.id, &op.generation_id, true).unwrap();
        // Progress counts the distinct paths copied.
        assert_eq!(total.borrow().clone(), Some(serde_json::json!(2)));
        let workspace = lock(&engine.store).unwrap().state.workspaces[&op.workspace_id].clone();
        let copies = workspace.copies.unwrap();
        let rows: Vec<_> = copies
            .iter()
            .map(|copy| (copy.pattern.as_str(), copy.path.as_deref()))
            .collect();
        assert_eq!(
            rows,
            [
                ("deps/*", Some("deps/left")),
                ("deps/*", Some("deps/right")),
                ("deps/left", Some("deps/left")),
            ]
        );
        // A second copy of deps/left would find its destination and record
        // destination_exists.
        assert!(
            copies
                .iter()
                .all(|copy| matches!(copy.outcome, Outcome::Cloned | Outcome::Copied)),
            "{copies:?}"
        );
        assert_eq!(copies[0].outcome, copies[2].outcome);
        for folder in ["deps/left", "deps/right"] {
            assert!(f.path("alpha").join(folder).join("lib").exists());
        }
        assert!(
            fs::read_dir(f.path("alpha").join("deps"))
                .unwrap()
                .all(|entry| !entry
                    .unwrap()
                    .file_name()
                    .to_string_lossy()
                    .starts_with(".hub-copy-")),
            "no staged copy remains"
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_resumed_later_row_deletes_its_own_staged_copy_before_taking_the_outcome() {
        let row = |pattern: &str, outcome| Copy {
            pattern: pattern.into(),
            path: Some("deps/left".into()),
            outcome,
            message: None,
        };
        for replaced_parent in [false, true] {
            let temp = TempDir::new().unwrap();
            let destination = temp.path().join("alpha");
            let outside = temp.path().join("outside");
            fs::create_dir_all(destination.join("deps/left")).unwrap();
            fs::create_dir_all(&outside).unwrap();
            // An older Hub staged row 1's own copy of deps/left before it stopped.
            let staged = copy::temporary("deps/left", "op", 1);
            let name = staged.rsplit_once('/').unwrap().1.to_owned();
            if replaced_parent {
                fs::write(outside.join(&name), "kept").unwrap();
                fs::remove_dir_all(destination.join("deps")).unwrap();
                std::os::unix::fs::symlink(&outside, destination.join("deps")).unwrap();
            } else {
                fs::write(destination.join(&staged), "staged").unwrap();
            }
            let mut copies = vec![
                row("deps/*", Outcome::Copied),
                row("deps/left", Outcome::Pending),
            ];
            let earlier = first_rows(&copies);
            settle_repeats(&mut copies, &earlier, &destination, "op", true);
            if replaced_parent {
                // Nothing is deleted through a parent replaced by a symlink.
                assert_eq!(copies[1].outcome, Outcome::Failed, "{copies:?}");
                assert_eq!(fs::read_to_string(outside.join(&name)).unwrap(), "kept");
            } else {
                assert_eq!(copies[1].outcome, Outcome::Copied, "{copies:?}");
                assert!(!destination.join(&staged).exists());
            }
        }
    }

    #[test]
    fn cancellation_keeps_the_outcome_of_a_path_an_earlier_pattern_copied() {
        let f = canonic_hub_checkout::test_support::Fixture::new();
        let (engine, op) = overlapping_patterns(&f);
        // Cancel while deps/left, the first match, is being placed.
        let watched = std::sync::Arc::clone(&engine);
        let operation = op.id.clone();
        BEFORE_PLACE.with(|hook| {
            *hook.borrow_mut() = Some(Box::new(move || {
                lock(&watched.store)
                    .unwrap()
                    .update(|state| {
                        state
                            .operations
                            .get_mut(&operation)
                            .unwrap()
                            .cancellation_requested = true;
                        Ok(())
                    })
                    .unwrap();
            }));
        });
        engine.work(&op.id, &op.generation_id, true).unwrap();
        let workspace = lock(&engine.store).unwrap().state.workspaces[&op.workspace_id].clone();
        let copies = workspace.copies.unwrap();
        let outcomes: Vec<_> = copies
            .iter()
            .map(|copy| (copy.path.as_deref(), copy.outcome))
            .collect();
        assert!(
            matches!(copies[0].outcome, Outcome::Cloned | Outcome::Copied),
            "{outcomes:?}"
        );
        assert_eq!(
            outcomes[1..],
            [
                (Some("deps/right"), Outcome::Cancelled),
                (Some("deps/left"), copies[0].outcome),
            ],
            "{outcomes:?}"
        );
        assert!(f.path("alpha").join("deps/left/lib").exists());
        assert!(!f.path("alpha").join("deps/right").exists());
    }

    #[test]
    fn live_views_show_the_current_copy_until_copying_ends() {
        use crate::workspaces::model::Action;
        use canonic_hub_checkout::test_support::Fixture;
        let f = Fixture::new();
        for folder in ["deps/left", "deps/right"] {
            fs::create_dir_all(f.source.join(folder)).unwrap();
            fs::write(f.source.join(folder).join("lib"), "dependency").unwrap();
        }
        let engine =
            std::sync::Arc::new(crate::workspaces::engine::Engine::open(&f.path("state")).unwrap());
        let (op, _) = engine
            .reserve_git_with_content(
                "alpha".into(),
                &f.source,
                &f.path("alpha"),
                "alpha",
                true,
                None,
                &crate::workspaces::model::id().unwrap(),
                None,
                vec!["deps/*".into()],
            )
            .unwrap();
        // The operation view and workspace status both show the position.
        let progress = |engine: &std::sync::Arc<crate::workspaces::engine::Engine>,
                        operation: &str| {
            let operation = engine
                .dispatch(Action::OperationProgress {
                    operation: operation.to_owned(),
                })
                .unwrap()["copying"]
                .clone();
            let status = engine
                .dispatch(Action::Status {
                    workspace: "alpha".into(),
                })
                .unwrap()["copying"]
                .clone();
            assert_eq!(operation, status);
            operation
        };
        // A pending preparation names its step; a settled one has none.
        let step = |engine: &std::sync::Arc<crate::workspaces::engine::Engine>| {
            engine
                .dispatch(Action::Status {
                    workspace: "alpha".into(),
                })
                .unwrap()["preparation"]["step"]
                .clone()
        };
        assert_eq!(step(&engine), "Waiting to start");
        let observed = std::rc::Rc::new(std::cell::RefCell::new(None));
        let during = std::rc::Rc::clone(&observed);
        let watched = std::sync::Arc::clone(&engine);
        let operation = op.id.clone();
        BEFORE_PLACE.with(|hook| {
            *hook.borrow_mut() = Some(Box::new(move || {
                *during.borrow_mut() = Some((progress(&watched, &operation), step(&watched)));
            }));
        });
        engine.work(&op.id, &op.generation_id, true).unwrap();
        assert_eq!(
            observed.borrow().clone(),
            Some((
                serde_json::json!({"done":0,"total":2,"path":"deps/left"}),
                serde_json::json!("Copying files into the checkout")
            ))
        );
        assert!(step(&engine).is_null());
        assert!(
            progress(&engine, &op.id).is_null(),
            "the position ends with copying"
        );
        assert!(lock(&engine.copying).unwrap().is_empty());
    }

    #[test]
    fn source_only_ignore_rules_never_dirty_the_prepared_checkout() {
        use canonic_hub_checkout::test_support::{Fixture, git};
        for older_revision in [false, true] {
            let f = Fixture::new();
            fs::write(f.source.join(".gitignore"), ".env\ndeps/\nlocal-cache/\n").unwrap();
            fs::create_dir(f.source.join("local-cache")).unwrap();
            fs::write(f.source.join("local-cache/work"), "cached").unwrap();
            if older_revision {
                git(&f.source, &["add", ".gitignore"]);
                git(&f.source, &["commit", "-m", "Ignore local cache"]);
            }
            let engine = std::sync::Arc::new(
                crate::workspaces::engine::Engine::open(&f.path("state")).unwrap(),
            );
            let (op, _) = engine
                .reserve_git_with_content(
                    "alpha".into(),
                    &f.source,
                    &f.path("alpha"),
                    "alpha",
                    true,
                    older_revision.then_some(f.commit.as_str()),
                    &crate::workspaces::model::id().unwrap(),
                    None,
                    vec!["local-cache".into()],
                )
                .unwrap();
            engine.work(&op.id, &op.generation_id, true).unwrap();
            let workspace = lock(&engine.store).unwrap().state.workspaces[&op.workspace_id].clone();
            assert_eq!(workspace.copies.unwrap()[0].outcome, Outcome::NotIgnored);
            assert!(!f.path("alpha").join("local-cache").exists());
            assert_eq!(git(&f.path("alpha"), &["status", "--porcelain"]), "");
        }
    }

    #[test]
    fn a_match_inside_an_ignored_folder_is_copied() {
        use canonic_hub_checkout::test_support::Fixture;
        let f = Fixture::new();
        fs::create_dir_all(f.source.join("deps/left")).unwrap();
        fs::write(f.source.join("deps/left/lib"), "dependency").unwrap();
        let engine =
            std::sync::Arc::new(crate::workspaces::engine::Engine::open(&f.path("state")).unwrap());
        let (op, _) = engine
            .reserve_git_with_content(
                "alpha".into(),
                &f.source,
                &f.path("alpha"),
                "alpha",
                true,
                None,
                &crate::workspaces::model::id().unwrap(),
                None,
                vec!["deps/*".into()],
            )
            .unwrap();
        engine.work(&op.id, &op.generation_id, true).unwrap();
        let workspace = lock(&engine.store).unwrap().state.workspaces[&op.workspace_id].clone();
        let copies = workspace.copies.unwrap();
        assert!(
            matches!(copies[0].outcome, Outcome::Cloned | Outcome::Copied),
            "{copies:?}"
        );
        assert!(f.path("alpha").join("deps/left/lib").exists());
    }

    #[cfg(unix)]
    #[test]
    fn destination_problems_become_outcomes_instead_of_errors() {
        let temp = TempDir::new().unwrap();
        let checkout = temp.path().join("checkout");
        let elsewhere = temp.path().join("elsewhere");
        fs::create_dir_all(checkout.join("apps")).unwrap();
        fs::create_dir(&elsewhere).unwrap();
        std::os::unix::fs::symlink(&elsewhere, checkout.join("apps/web")).unwrap();
        let path = "apps/web/node_modules";
        let message = prepare(&checkout, path, &checkout.join(path)).unwrap_err();
        assert!(message.contains("destination parent"), "{message}");
        assert_eq!(fs::read_dir(&elsewhere).unwrap().count(), 0);
        fs::create_dir_all(checkout.join("lib/vendor")).unwrap();
        assert_eq!(
            prepare(&checkout, "lib/vendor", &checkout.join("lib/vendor")),
            Ok(false)
        );
        assert_eq!(
            prepare(&checkout, "new/vendor", &checkout.join("new/vendor")),
            Ok(true)
        );
        assert!(checkout.join("new").is_dir());
        // A destination that appeared during the copy is never overwritten.
        let staged = checkout.join("lib/.hub-copy-op-0");
        fs::write(&staged, "copied").unwrap();
        assert_eq!(
            place(&staged, &checkout.join("lib/vendor"), Outcome::Cloned),
            Ok(Outcome::DestinationExists)
        );
        assert!(!staged.exists());
        fs::write(&staged, "copied").unwrap();
        assert_eq!(
            place(&staged, &checkout.join("lib/env"), Outcome::Copied),
            Ok(Outcome::Copied)
        );
        assert_eq!(
            fs::read_to_string(checkout.join("lib/env")).unwrap(),
            "copied"
        );
    }

    #[test]
    fn copied_paths_name_both_revisions_only_when_the_source_has_another_commit() {
        use canonic_hub_checkout::test_support::{Fixture, git};
        let f = Fixture::new();
        fs::write(f.source.join("tracked"), "later\n").unwrap();
        git(&f.source, &["commit", "-am", "later"]);
        let later = git(&f.source, &["rev-parse", "HEAD"]);
        fs::create_dir(f.source.join("deps")).unwrap();
        fs::write(f.source.join("deps/client"), "generated").unwrap();
        let engine = std::sync::Arc::new(Engine::open(&f.path("state")).unwrap());
        let copied = |name: &str, from: &str| {
            let (op, _) = engine
                .reserve_git_with_content(
                    name.into(),
                    &f.source,
                    &f.path(name),
                    name,
                    true,
                    Some(from),
                    &crate::workspaces::model::id().unwrap(),
                    None,
                    vec!["deps".into(), "missing".into()],
                )
                .unwrap();
            engine.work(&op.id, &op.generation_id, true).unwrap();
            lock(&engine.store).unwrap().state.workspaces[&op.workspace_id]
                .copies
                .clone()
                .unwrap()
        };
        let same = copied("same", "HEAD");
        assert!(matches!(same[0].outcome, Outcome::Cloned | Outcome::Copied));
        assert_eq!(same[0].message, None);
        let older = copied("older", "HEAD^");
        let message = older[0].message.as_deref().unwrap();
        assert!(message.contains(&later[..12]), "{message}");
        assert!(message.contains(&f.commit[..12]), "{message}");
        assert_eq!(older[1].outcome, Outcome::Missing);
        assert_eq!(older[1].message, None);
    }

    #[cfg(unix)]
    #[test]
    fn an_unreadable_source_folder_fails_only_its_own_pattern() {
        use std::os::unix::fs::PermissionsExt;
        let temp = TempDir::new().unwrap();
        let source = temp.path();
        fs::create_dir_all(source.join("apps/web/node_modules")).unwrap();
        fs::write(source.join(".env"), "SECRET=fixture").unwrap();
        fs::set_permissions(source.join("apps"), fs::Permissions::from_mode(0o000)).unwrap();
        let copies = expand(
            source,
            &[".env".to_owned(), "apps/*/node_modules".to_owned()],
        );
        fs::set_permissions(source.join("apps"), fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(copies[0].path.as_deref(), Some(".env"));
        assert_eq!(copies[0].outcome, Outcome::Pending);
        assert_eq!(copies[1].outcome, Outcome::Failed, "{copies:?}");
        assert!(
            copies[1]
                .message
                .as_deref()
                .is_some_and(|message| message.starts_with("cannot list matches")),
            "{copies:?}"
        );
    }
}
