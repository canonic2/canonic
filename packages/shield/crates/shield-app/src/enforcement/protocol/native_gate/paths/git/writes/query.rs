//! Bounded read-only Git inspection with fixed settings and no inherited Git environment.
use super::tree::{Query, RebaseStep};
use std::{
    path::Path,
    process::{Command, Stdio},
    time::{Duration, Instant},
};

/// Where inspection Git runs: its folder and, for a verified explicit layout,
/// the repository and worktree the submitted command named.
#[derive(Clone, Copy)]
pub(super) struct Repo<'a> {
    pub(super) base: &'a Path,
    pub(super) layout: Option<(&'a Path, &'a Path)>,
}

pub(in crate::enforcement::protocol::native_gate::paths::git) fn worktree_root(
    base: &Path,
) -> Option<std::path::PathBuf> {
    let deadline = Instant::now() + Duration::from_secs(2);
    crate::diagnostics::trace::count("git.worktree_root_queries", 1);
    let mut discover = command(Repo { base, layout: None })?;
    discover.args(["rev-parse", "--path-format=absolute", "--show-toplevel"]);
    let text = stdout(discover, deadline)?;
    let text = text.strip_suffix('\n')?;
    if text.contains(['\n', '\r']) {
        return None;
    }
    let root = Path::new(text).canonicalize().ok()?;
    root.is_absolute().then_some(root)
}

/// Whether every object name resolves to a commit, in one bounded
/// `cat-file --batch-check` query. A blob, tree, tag, missing object or failed
/// query answers false.
pub(in crate::enforcement::protocol::native_gate::paths::git) fn all_commits(
    base: &Path,
    names: &[&str],
) -> bool {
    let deadline = Instant::now() + Duration::from_secs(2);
    let Some(mut check) = command(Repo { base, layout: None }) else {
        return false;
    };
    check.args(["cat-file", "--batch-check=%(objecttype)"]);
    let input: String = names.iter().flat_map(|name| [*name, "\n"]).collect();
    let Some((status, bytes, total)) = execute_with(check, Some(input.into_bytes()), deadline)
    else {
        return false;
    };
    status.success()
        && total == bytes.len() as u64
        && std::str::from_utf8(&bytes).is_ok_and(|text| {
            let types: Vec<_> = text.lines().collect();
            types.len() == names.len() && types.iter().all(|kind| *kind == "commit")
        })
}

/// The inspection Git, running in `repo`; None when the host has none.
#[cfg(not(windows))]
#[expect(
    clippy::unnecessary_wraps,
    reason = "Windows can lack a usable Git; both share one signature"
)]
fn command(repo: Repo<'_>) -> Option<Command> {
    let mut command = Command::new(crate::execution::GIT_EXECUTABLE);
    command
        .current_dir(repo.base)
        .env_clear()
        .args(crate::execution::GIT_SETTINGS);
    if let Some((git_dir, work_tree)) = repo.layout {
        command
            .arg("--git-dir")
            .arg(git_dir)
            .arg("--work-tree")
            .arg(work_tree);
    }
    configure(&mut command, "/dev/null");
    Some(command)
}

#[cfg(windows)]
fn command(repo: Repo<'_>) -> Option<Command> {
    let mut command = shield_native::windows_git_command().ok()?;
    command
        .arg("-C")
        .arg(shield_native::windows_git_path(repo.base).ok()?)
        .args(shield_native::GIT_SETTINGS.map(|setting| setting.replace("/dev/null", "NUL")));
    if let Some((git_dir, work_tree)) = repo.layout {
        command
            .arg("--git-dir")
            .arg(shield_native::windows_git_path(git_dir).ok()?)
            .arg("--work-tree")
            .arg(shield_native::windows_git_path(work_tree).ok()?);
    }
    configure(&mut command, "NUL");
    Some(command)
}

fn configure(command: &mut Command, null: &str) {
    command
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", null)
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("LC_ALL", "C")
        .stdin(Stdio::null())
        .stderr(Stdio::null());
    // These file systems open `.SHIELD` as `.shield`.
    if cfg!(any(windows, target_os = "macos")) {
        command.arg("--icase-pathspecs");
    }
}

/// Names, beyond ASCII case, that the file system can open as a protected one.
/// A change to any path with such a component counts. Windows opens short names
/// (`SHIELD~1`), drops trailing dots and spaces, and splits at `:` and `\`.
/// macOS folds these letters to `s`, `k`, `ff`, `fi`, `fl`, `ffi`, `ffl` and `st`.
const ALIASES: &[&str] = if cfg!(windows) {
    &["*~[0-9]*", "*[. ]", "*[:\\\\]*"]
} else if cfg!(target_os = "macos") {
    &[
        "*\u{17f}*",
        "*\u{212a}*",
        "*\u{fb00}*",
        "*\u{fb01}*",
        "*\u{fb02}*",
        "*\u{fb03}*",
        "*\u{fb04}*",
        "*\u{fb05}*",
        "*\u{fb06}*",
    ]
} else {
    &[]
};

/// Pathspecs for every file with an [`ALIASES`] component.
fn aliases() -> impl Iterator<Item = String> {
    ALIASES.iter().flat_map(|name| {
        [
            format!(":(top,glob)**/{name}"),
            format!(":(top,glob)**/{name}/**"),
        ]
    })
}

/// `paths` as Git reads them; None for one Git for Windows cannot name.
#[cfg_attr(
    not(windows),
    expect(
        clippy::unnecessary_wraps,
        reason = "only Git for Windows refuses some names"
    )
)]
fn pathspecs(paths: &[std::path::PathBuf]) -> Option<Vec<std::ffi::OsString>> {
    #[cfg(not(windows))]
    return Some(paths.iter().map(|path| path.clone().into()).collect());
    #[cfg(windows)]
    paths
        .iter()
        .map(|path| Some(shield_native::windows_git_path(path).ok()?.into()))
        .collect()
}

/// Drain output even after the capture bound, without retaining it. Every child
/// is reaped at the same deadline; no inherited hooks, filters or transports run.
fn execute(
    command: Command,
    deadline: Instant,
) -> Option<(std::process::ExitStatus, Vec<u8>, u64)> {
    execute_with(command, None, deadline)
}

/// The complete text output of a command that succeeds.
fn stdout(command: Command, deadline: Instant) -> Option<String> {
    let (status, bytes, total) = execute(command, deadline)?;
    if !status.success() || total != bytes.len() as u64 {
        return None;
    }
    String::from_utf8(bytes).ok()
}

/// Like [`execute`], writing `input` to the child's standard input.
fn execute_with(
    mut command: Command,
    input: Option<Vec<u8>>,
    deadline: Instant,
) -> Option<(std::process::ExitStatus, Vec<u8>, u64)> {
    use std::io::{Read, Write};
    if Instant::now() >= deadline {
        return None;
    }
    command.stdout(Stdio::piped());
    if input.is_some() {
        command.stdin(Stdio::piped());
    }
    let mut child = command.spawn().ok()?;
    crate::diagnostics::trace::count("git.inspection_processes", 1);
    // A child that exits early closes its input; the writer then fails and ends.
    let writer = input.zip(child.stdin.take()).map(|(bytes, mut stdin)| {
        std::thread::spawn(move || {
            let _ = stdin.write_all(&bytes);
        })
    });
    let mut output = child.stdout.take()?;
    let reader = std::thread::spawn(move || {
        let mut bytes = Vec::new();
        output.by_ref().take(65_536).read_to_end(&mut bytes).ok()?;
        let discarded = std::io::copy(&mut output, &mut std::io::sink()).ok()?;
        let total = bytes.len() as u64 + discarded;
        Some((bytes, total))
    });
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(2));
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
        }
    };
    if let Some(writer) = writer {
        writer.join().ok()?;
    }
    let (bytes, total) = reader.join().ok()??;
    Some((status?, bytes, total))
}

pub(super) fn run(base: Repo<'_>, owner: &Path, root: &Path, query: &Query) -> Option<bool> {
    let deadline = Instant::now() + Duration::from_secs(2);
    let paths = match query {
        Query::Diff { paths, .. }
        | Query::Staged { paths }
        | Query::Untracked { paths }
        | Query::Stash { paths, .. }
        | Query::Rebase { paths, .. }
        | Query::Sequence { paths, .. } => paths,
    };
    // Protected configuration belongs to the worktree Git actually writes. Keep the
    // enrolled project's paths too when that repository contains them. A path
    // in or at one of the project's bundles, such as its private state under
    // explicit policy, maps to the same path in this worktree's bundle. An
    // explicit external policy selection stays unknown, never silently omitted.
    // Resolving reads the disk, so each name is resolved once for all paths.
    let bundles: Vec<_> = crate::review::integrations::POLICY_BUNDLES
        .into_iter()
        .map(|name| (name, super::resolve_existing(&owner.join(name))))
        .collect();
    let mut selected = Vec::new();
    for path in paths {
        if path.starts_with(root) {
            selected.push(path.clone());
        }
        let mapped = bundles.iter().find_map(|(bundle, resolved)| {
            let inside = path.strip_prefix(resolved).ok()?;
            let bundle = root.join(bundle);
            Some(if inside.as_os_str().is_empty() {
                bundle
            } else {
                bundle.join(inside)
            })
        });
        match mapped {
            Some(mapped) => selected.push(mapped),
            None if !path.starts_with(root) => return None,
            None => {}
        }
    }
    selected.sort();
    selected.dedup();
    if selected.is_empty() {
        return None;
    }
    match query {
        Query::Diff { revisions, .. } => diff(base, &[], revisions, &selected, deadline),
        Query::Staged { .. } => diff(base, &["--cached"], &["HEAD"], &selected, deadline),
        Query::Untracked { .. } => {
            let mut listing = command(base)?;
            listing
                .args(["ls-files", "--others", "--exclude-standard", "-z", "--"])
                .args(pathspecs(&selected)?);
            let (status, _, total) = execute(listing, deadline)?;
            status.success().then_some(total > 0)
        }
        Query::Stash { reference, .. } => stash(base, reference, &selected, deadline),
        Query::Rebase { step, .. } => rebase(base, *step, &selected, deadline),
        Query::Sequence { step, .. } => sequence(base, *step, &selected, deadline),
    }
}

/// Whether the next step of the cherry-pick or revert in progress changes the
/// policy files. Continuing commits the staged result, which leaves the
/// working tree, then applies each commit the sequencer's todo list names;
/// aborting returns the tree to the tip the sequence started from. A single
/// pick keeps no sequencer: continuing only commits, and aborting returns to
/// `HEAD`.
fn sequence(
    base: Repo<'_>,
    step: RebaseStep,
    paths: &[std::path::PathBuf],
    deadline: Instant,
) -> Option<bool> {
    let mut locate = command(base)?;
    locate.args([
        "rev-parse",
        "--path-format=absolute",
        "--git-path",
        "sequencer",
    ]);
    let text = stdout(locate, deadline)?;
    let state = Path::new(text.strip_suffix('\n')?);
    match std::fs::symlink_metadata(state) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return match step {
                RebaseStep::Remaining => Some(false),
                RebaseStep::Abort => diff(base, &[], &["HEAD"], paths, deadline),
            };
        }
        Ok(metadata) if metadata.is_dir() => {}
        _ => return None,
    }
    match step {
        RebaseStep::Remaining => applies_todo(base, &state.join("todo"), paths, deadline),
        RebaseStep::Abort => restores_tip(base, &state.join("head"), paths, deadline),
    }
}

/// Whether returning the working tree to the tip recorded in `file` changes
/// the policy files.
fn restores_tip(
    base: Repo<'_>,
    file: &Path,
    paths: &[std::path::PathBuf],
    deadline: Instant,
) -> Option<bool> {
    let tip = read_state(file)?;
    let tip = tip.trim();
    if !object_id(tip) {
        return None;
    }
    diff(base, &[], &[tip], paths, deadline)
}

/// Whether a commit the todo list in `file` still applies changes the policy
/// files.
fn applies_todo(
    base: Repo<'_>,
    file: &Path,
    paths: &[std::path::PathBuf],
    deadline: Instant,
) -> Option<bool> {
    let todo = read_state(file)?;
    let ids = todo_commits(&todo)?;
    Some(!ids.is_empty() && touched(base, &ids, paths, deadline)?)
}

/// Whether applying a stash changes `paths`: its saved worktree and index
/// against its base, the working tree it merges into against that base (where
/// a rename can carry a stashed edit), and any untracked-file parent.
fn stash(
    base: Repo<'_>,
    reference: &str,
    paths: &[std::path::PathBuf],
    deadline: Instant,
) -> Option<bool> {
    let mut parents = command(base)?;
    parents.args([
        "rev-list",
        "--parents",
        "-n",
        "1",
        "--end-of-options",
        reference,
    ]);
    let listed = stdout(parents, deadline)?;
    let ids: Vec<_> = listed.split_whitespace().collect();
    if !(ids.len() == 3 || ids.len() == 4) || !ids.iter().all(|id| object_id(id)) {
        return None;
    }
    // Compare both saved worktree and index with the stash's base;
    // --index cannot hide a policy edit absent from the saved worktree.
    // Applying merges the base, the working tree and the stash, so the
    // working tree must also match the base on the protected paths.
    let comparisons: [&[&str]; 3] = [&[ids[1], ids[0]], &[ids[1], ids[2]], &[ids[1]]];
    for revisions in comparisons {
        if diff(base, &[], revisions, paths, deadline)? {
            return Some(true);
        }
    }
    match ids.get(3) {
        Some(untracked) => {
            let empty = if untracked.len() == 40 {
                EMPTY_TREE_SHA1
            } else {
                EMPTY_TREE_SHA256
            };
            diff(base, &[], &[empty, untracked], paths, deadline)
        }
        None => Some(false),
    }
}

/// Git's built-in empty tree, against which every file of a tree is a change.
const EMPTY_TREE_SHA1: &str = "4b825dc642cb6eb9a060e54bf8d69288fbee4904";
const EMPTY_TREE_SHA256: &str = "6ef19b41225c5369f1c104d45d8d85efa9b057b53b14b4b9b939dd74decc5321";

/// Largest rebase state file read, and most todo commits checked: `HEAD` and
/// each commit and its parent, one 65-byte SHA-256 line each, stay within the
/// output bound.
const REBASE_STATE_BYTES: u64 = 262_144;
const REBASE_COMMITS: usize = 500;

/// Whether the next step of the rebase in progress changes the policy files.
/// Continuing applies each remaining todo commit as a merge of its parent,
/// `HEAD` and itself; aborting returns the working tree to the original tip.
/// Finishing or aborting also applies the autostash. A todo step other than
/// applying, dropping or stopping (exec, merge, label, reset, update-ref), the
/// apply backend's patch queue, or unreadable state is unknown.
fn rebase(
    base: Repo<'_>,
    step: RebaseStep,
    paths: &[std::path::PathBuf],
    deadline: Instant,
) -> Option<bool> {
    let mut locate = command(base)?;
    locate.args([
        "rev-parse",
        "--path-format=absolute",
        "--git-path",
        "rebase-merge",
        "--git-path",
        "rebase-apply",
    ]);
    let text = stdout(locate, deadline)?;
    let [merge, apply] = text.lines().map(Path::new).collect::<Vec<_>>()[..] else {
        return None;
    };
    let state = match step {
        RebaseStep::Abort => [merge, apply].into_iter().find(|state| state.is_dir())?,
        RebaseStep::Remaining => merge,
    };
    let changed = match step {
        RebaseStep::Abort => restores_tip(base, &state.join("orig-head"), paths, deadline)?,
        RebaseStep::Remaining => {
            applies_todo(base, &state.join("git-rebase-todo"), paths, deadline)?
        }
    };
    if changed {
        return Some(true);
    }
    // A missing autostash is the common case; any other state is unknown.
    let autostash = state.join("autostash");
    if std::fs::symlink_metadata(&autostash)
        .is_err_and(|error| error.kind() == std::io::ErrorKind::NotFound)
    {
        return Some(false);
    }
    let reference = read_state(&autostash)?;
    let reference = reference.trim();
    if !object_id(reference) {
        return None;
    }
    stash(base, reference, paths, deadline)
}

/// A bounded regular state file. Opening never blocks on a named pipe or
/// follows a final link, and the opened descriptor must be a regular file.
fn read_state(path: &Path) -> Option<String> {
    use std::io::Read;
    #[cfg(unix)]
    use std::os::unix::fs::OpenOptionsExt;
    #[cfg(windows)]
    use std::os::windows::fs::OpenOptionsExt;
    #[cfg(unix)]
    let flags = nix::fcntl::OFlag::O_NOFOLLOW.bits() | nix::fcntl::OFlag::O_NONBLOCK.bits();
    // FILE_FLAG_OPEN_REPARSE_POINT: a link opens as itself, not a regular file.
    #[cfg(windows)]
    let flags = 0x0020_0000;
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(flags)
        .open(path)
        .ok()?;
    if !file.metadata().ok()?.is_file() {
        return None;
    }
    let mut text = String::new();
    file.take(REBASE_STATE_BYTES + 1)
        .read_to_string(&mut text)
        .ok()?;
    (text.len() as u64 <= REBASE_STATE_BYTES).then_some(text)
}

/// The commits a rebase or sequencer todo list still applies; None for a step
/// that does something else or a line this reader does not know. A revert
/// changes the same paths as its commit.
fn todo_commits(todo: &str) -> Option<Vec<&str>> {
    let mut ids = Vec::new();
    for line in todo.lines().map(str::trim) {
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let mut words = line.split_whitespace();
        match words.next()? {
            "pick" | "p" | "reword" | "r" | "edit" | "e" | "squash" | "s" | "revert" => {
                ids.push(words.next()?);
            }
            "fixup" | "f" => {
                let word = words.next()?;
                ids.push(if matches!(word, "-C" | "-c") {
                    words.next()?
                } else {
                    word
                });
            }
            "drop" | "d" | "break" | "b" | "noop" => {}
            _ => return None,
        }
    }
    let known = ids.len() <= REBASE_COMMITS
        && ids
            .iter()
            .all(|id| (4..=64).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_hexdigit()));
    known.then_some(ids)
}

fn object_id(word: &str) -> bool {
    [40, 64].contains(&word.len()) && word.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Whether replaying any commit can change `paths`. A pick merges the commit's
/// parent, `HEAD` and the commit, so it can write a protected path the commit
/// changes, or one that differs between its parent and `HEAD`, where a rename
/// or directory rename can carry the commit's edits. One resolution of `HEAD`,
/// each commit and its first parent (a root commit is unknown), then one
/// `git diff-tree --stdin` over every commit and parent-to-`HEAD` pair.
fn touched(
    base: Repo<'_>,
    ids: &[&str],
    paths: &[std::path::PathBuf],
    deadline: Instant,
) -> Option<bool> {
    let mut resolve = command(base)?;
    resolve.args(["rev-parse", "HEAD^{commit}"]).args(
        ids.iter()
            .flat_map(|id| [format!("{id}^{{commit}}"), format!("{id}^")]),
    );
    let resolved = stdout(resolve, deadline)?;
    let full: Vec<_> = resolved.lines().collect();
    if full.len() != 1 + 2 * ids.len() || !full.iter().all(|id| object_id(id)) {
        return None;
    }
    let head = full[0];
    let mut input = String::new();
    for pair in full[1..].chunks(2) {
        for part in [pair[0], "\n", pair[1], " ", head, "\n"] {
            input.push_str(part);
        }
    }
    let mut changes = command(base)?;
    changes
        .args([
            "diff-tree",
            "--stdin",
            "-r",
            "-m",
            "--no-commit-id",
            "--name-only",
            "--no-ext-diff",
            "--no-textconv",
            "--ignore-submodules=all",
            "--",
        ])
        .args(pathspecs(paths)?)
        .args(aliases());
    let (status, _, total) = execute_with(changes, Some(input.into_bytes()), deadline)?;
    status.success().then_some(total > 0)
}

fn diff(
    base: Repo<'_>,
    options: &[&str],
    revisions: &[impl AsRef<std::ffi::OsStr>],
    paths: &[std::path::PathBuf],
    deadline: Instant,
) -> Option<bool> {
    let mut query = command(base)?;
    query
        .args([
            "diff",
            "--quiet",
            "--no-ext-diff",
            "--no-textconv",
            "--ignore-submodules=all",
        ])
        .args(options)
        .arg("--end-of-options")
        .args(revisions)
        .arg("--")
        .args(pathspecs(paths)?)
        .args(aliases());
    match execute(query, deadline)?.0.code() {
        Some(0) => Some(false),
        Some(1) => Some(true),
        _ => None,
    }
}
