//! Git commands that move the working tree to other committed content:
//! branch switches, hard resets, merges, rebases, cherry-picks, reverts,
//! stashes and cleans. Their writes follow ordinary policy unless they change
//! the policy files; each plan names the read-only Git queries that tell, or
//! says that none can.
use super::{Target, has, operands, widens};
use std::path::PathBuf;

/// What a command does to the policy files in the working tree.
pub(super) enum Plan {
    /// Leaves them as they are.
    Leaves,
    /// A routine command, recognized as such, whose result no query predicts.
    Unpredictable,
    /// Runs a command given as text, can remove protected files, or has a form
    /// not recognized here; the user decides.
    Asks,
    /// Changes them when any query finds a difference.
    Queries(Vec<Query>),
}

/// A read-only Git question about protected paths.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Query {
    /// `git diff --quiet` over `paths`: between two revisions, between a
    /// revision and the working tree, or with none between the index and the
    /// working tree. `A...B` compares `B` with the merge base.
    Diff {
        revisions: Vec<String>,
        paths: Vec<PathBuf>,
    },
    /// Under explicit access after a prior mutation, a lone existing file is
    /// path-only unless it also names a current tree-ish revision.
    DiffIfRevision {
        revision: String,
        paths: Vec<PathBuf>,
    },
    /// A stash records the index as its second parent, even for a scoped push.
    Staged { paths: Vec<PathBuf> },
    /// Untracked files under `paths` that no ignore rule keeps.
    Untracked { paths: Vec<PathBuf> },
    /// A stash's worktree, index and optional untracked trees against its base.
    Stash {
        reference: String,
        paths: Vec<PathBuf>,
    },
    /// The rebase in progress, read from its state in the Git folder.
    Rebase {
        step: RebaseStep,
        paths: Vec<PathBuf>,
    },
    /// The cherry-pick or revert in progress, read from its sequencer state.
    Sequence {
        step: RebaseStep,
        paths: Vec<PathBuf>,
    },
}

/// What a rebase, cherry-pick or revert in progress does next to the working
/// tree.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum RebaseStep {
    /// Applies the commits its todo list still names, each against its parent.
    Remaining,
    /// Returns to the branch tip the rebase started from.
    Abort,
}

impl Query {
    /// The protected path a change is reported under.
    pub(super) fn path(&self) -> Option<&PathBuf> {
        match self {
            Self::Diff { paths, .. }
            | Self::DiffIfRevision { paths, .. }
            | Self::Staged { paths }
            | Self::Untracked { paths }
            | Self::Stash { paths, .. }
            | Self::Rebase { paths, .. }
            | Self::Sequence { paths, .. } => paths.first(),
        }
    }
}

pub(super) fn plan(target: &Target, subcommand: &str, rest: &[&str]) -> Plan {
    match subcommand {
        "checkout" => checkout(target, rest),
        "switch" => switch(target, rest),
        "reset" => reset(target, rest),
        "merge" => merge(target, rest),
        "rebase" => rebase(target, rest),
        "cherry-pick" | "revert" => pick(target, rest),
        "stash" => match rest.first().copied() {
            Some("apply" | "pop") => stash_restore(target, &rest[1..]),
            _ => stash_options(rest).map_or(Plan::Leaves, |options| stash(target, options)),
        },
        "clean" => clean(target, rest),
        // Bisection checks out commits no query names.
        "bisect" => match rest.first().copied() {
            None | Some("log" | "view" | "visualize" | "visualise" | "terms" | "help") => {
                Plan::Leaves
            }
            Some("run") => Plan::Asks,
            Some(_) => Plan::Unpredictable,
        },
        // Narrowing the patterns removes files, ignored ones included.
        "sparse-checkout" => match rest.first().copied() {
            None | Some("list" | "check-rules") => Plan::Leaves,
            Some(_) => Plan::Asks,
        },
        // A pull merges what it fetches, which is unknown until it runs.
        "pull" => Plan::Unpredictable,
        "filter-branch" => Plan::Asks,
        _ => Plan::Leaves,
    }
}

/// The options of a `git stash` that saves changes, which resets the working
/// tree; None for the other stash commands.
pub(super) fn stash_options<'a>(rest: &'a [&'a str]) -> Option<&'a [&'a str]> {
    match rest.first().copied() {
        None => Some(rest),
        Some("push" | "save") => Some(&rest[1..]),
        Some(word) if word.starts_with('-') => Some(rest),
        Some(_) => None,
    }
}

/// A revision as Git reads it from a command line; None for a word Git would
/// read as an option.
fn revision(word: &str) -> Option<String> {
    match word {
        "-" => Some("@{-1}".to_owned()),
        _ if word.is_empty() || word.starts_with('-') => None,
        _ => Some(word.to_owned()),
    }
}

/// The policy files differ between the working tree and `word`.
fn against(target: &Target, word: &str) -> Plan {
    revision(word).map_or(Plan::Asks, |revision| {
        Plan::Queries(vec![target.diff(vec![revision])])
    })
}

/// Each revision's side changes the policy files since its merge base with
/// `HEAD`.
fn incoming(target: &Target, words: &[&str]) -> Plan {
    words
        .iter()
        .map(|word| revision(word).map(|revision| target.diff(vec![format!("HEAD...{revision}")])))
        .collect::<Option<Vec<_>>>()
        .map_or(Plan::Asks, Plan::Queries)
}

impl Target<'_> {
    fn diff(&self, revisions: Vec<String>) -> Query {
        Query::Diff {
            revisions,
            paths: self.tracked_paths(),
        }
    }
}

/// `git checkout <branch>` and its forms that create a branch move the tree
/// to a revision; with paths it writes only them, which the path checks
/// cover.
fn checkout(target: &Target, rest: &[&str]) -> Plan {
    const VALUED: &[&str] = &["-b", "-B", "--orphan", "--conflict", "--pathspec-from-file"];
    if has(rest, &["-p", "--patch"], VALUED) || widens(rest, &["--pathspec-from-file"], VALUED) {
        return Plan::Leaves;
    }
    let creates = has(rest, &["-b", "-B", "--orphan"], VALUED);
    let (words, separator) = operands(rest, VALUED);
    let (revisions, paths) = words.split_at(separator.unwrap_or(words.len()));
    if !paths.is_empty() {
        return Plan::Leaves;
    }
    match revisions {
        [] if widens(rest, &["-f", "--force"], VALUED) => against(target, "HEAD"),
        [] => Plan::Leaves,
        // Git reads a lone existing path as a path, and refuses a word that
        // is both. After an earlier mutation that could remove the file,
        // legacy asks unconditionally and explicit access checks whether the
        // word also resolves to a current revision.
        [word] if separator.is_none() && !creates && target.base.join(word).exists() => {
            if target.reach.filesystem_known {
                Plan::Leaves
            } else if target.reach.guard.explicit_access() {
                Plan::Queries(vec![Query::DiffIfRevision {
                    revision: (*word).to_owned(),
                    paths: target.tracked_paths(),
                }])
            } else {
                against(target, word)
            }
        }
        [revision] => against(target, revision),
        // Without `--`, a revision followed by paths.
        _ if separator.is_none() => Plan::Leaves,
        _ => Plan::Asks,
    }
}

/// `git switch <branch>`, or the start point of a branch it creates.
fn switch(target: &Target, rest: &[&str]) -> Plan {
    const VALUED: &[&str] = &[
        "-c",
        "-C",
        "--create",
        "--force-create",
        "--orphan",
        "--conflict",
    ];
    // An orphan branch starts with no tracked files.
    if widens(rest, &["--orphan"], VALUED) {
        return Plan::Asks;
    }
    match operands(rest, VALUED).0.as_slice() {
        [] if widens(rest, &["-f", "--force", "--discard-changes"], VALUED) => {
            against(target, "HEAD")
        }
        [] => Plan::Leaves,
        [revision] => against(target, revision),
        _ => Plan::Asks,
    }
}

/// `git reset --hard`, `--merge` and `--keep` move the tree to a revision;
/// other modes change only the index and `HEAD`.
fn reset(target: &Target, rest: &[&str]) -> Plan {
    const VALUED: &[&str] = &["--pathspec-from-file"];
    if !widens(rest, &["--hard", "--merge", "--keep"], VALUED) {
        return Plan::Leaves;
    }
    let (words, separator) = operands(rest, VALUED);
    match words.split_at(separator.unwrap_or(words.len())) {
        ([], []) => against(target, "HEAD"),
        ([revision], []) => against(target, revision),
        _ => Plan::Asks,
    }
}

/// `git merge` brings in what each revision changed since the merge base;
/// `--abort` returns the tree to `HEAD`.
fn merge(target: &Target, rest: &[&str]) -> Plan {
    const VALUED: &[&str] = &[
        "-m",
        "-F",
        "-s",
        "-X",
        "--message",
        "--file",
        "--strategy",
        "--strategy-option",
        "--into-name",
    ];
    if has(rest, &["--abort"], VALUED) {
        return against(target, "HEAD");
    }
    if has(rest, &["--quit", "--continue"], VALUED) {
        return Plan::Leaves;
    }
    let words = operands(rest, VALUED).0;
    if words.is_empty() {
        incoming(target, &["@{upstream}"])
    } else {
        incoming(target, &words)
    }
}

/// `git rebase [<upstream>]` replays local commits on what the upstream
/// changed since the merge base. Continuing a rebase applies the commits its
/// todo list still names, skipping first resets the tree to `HEAD`, and
/// aborting returns it to the original tip. With `--onto` the tree moves to the
/// new base first. An interactive rebase produces a tree no query names, since
/// an editor writes the todo list, and so does rebasing another branch, whose
/// edits a rename in the new base can carry into the policy files.
fn rebase(target: &Target, rest: &[&str]) -> Plan {
    const VALUED: &[&str] = &[
        "-s",
        "-X",
        "-x",
        "--strategy",
        "--strategy-option",
        "--exec",
        "--empty",
    ];
    let state = |step| Query::Rebase {
        step,
        paths: target.tracked_paths(),
    };
    match rest {
        ["--continue"] => return Plan::Queries(vec![state(RebaseStep::Remaining)]),
        ["--skip"] => {
            return Plan::Queries(vec![
                target.diff(vec!["HEAD".to_owned()]),
                state(RebaseStep::Remaining),
            ]);
        }
        ["--abort"] => return Plan::Queries(vec![state(RebaseStep::Abort)]),
        _ => {}
    }
    if has(
        rest,
        &["--quit", "--edit-todo", "--show-current-patch"],
        VALUED,
    ) {
        return Plan::Leaves;
    }
    let (onto, rest) = split_onto(rest);
    // An abbreviated or repeated `--onto` is still in `rest`.
    if widens(
        &rest,
        &["--abort", "--continue", "--skip", "-x", "--exec", "--onto"],
        VALUED,
    ) {
        return Plan::Asks;
    }
    if widens(&rest, &["-i", "--interactive", "--root"], VALUED) {
        return Plan::Unpredictable;
    }
    let words = operands(&rest, VALUED).0;
    match (onto, words.as_slice()) {
        (None, []) => incoming(target, &["@{upstream}"]),
        (None, [upstream]) => incoming(target, &[upstream]),
        (Some(onto), []) => replay(target, onto, "@{upstream}"),
        (Some(onto), [upstream]) => replay(target, onto, upstream),
        (_, [_, _]) => Plan::Unpredictable,
        _ => Plan::Asks,
    }
}

/// The value of a rebase's `--onto` and the words without it.
fn split_onto<'a>(rest: &[&'a str]) -> (Option<&'a str>, Vec<&'a str>) {
    let mut words = Vec::new();
    let mut iter = rest.iter().copied();
    while let Some(word) = iter.next() {
        let onto = if word == "--onto" {
            iter.next()
        } else {
            word.strip_prefix("--onto=")
        };
        if onto.is_some() {
            words.extend(iter);
            return (onto, words);
        }
        words.push(word);
    }
    (None, words)
}

/// Moves the tree to `onto`, then applies what the local commits changed since
/// the merge base with `upstream`.
fn replay(target: &Target, onto: &str, upstream: &str) -> Plan {
    // `A...B` names a merge base here but a comparison to `git diff`.
    let name = |word| revision(word).filter(|name| !name.contains(".."));
    let (Some(onto), Some(upstream)) = (name(onto), name(upstream)) else {
        return Plan::Asks;
    };
    Plan::Queries(vec![
        target.diff(vec![onto]),
        target.diff(vec![format!("{upstream}...HEAD")]),
    ])
}

/// `git cherry-pick` and `git revert` apply what each named commit changed.
/// Continuing commits the staged result and applies the commits the sequencer
/// still names, skipping first resets the tree to `HEAD`, and aborting returns
/// it to the tip the sequence started from.
fn pick(target: &Target, rest: &[&str]) -> Plan {
    const VALUED: &[&str] = &["-m", "-X", "--mainline", "--strategy", "--strategy-option"];
    if has(rest, &["--quit"], VALUED) {
        return Plan::Leaves;
    }
    let state = |step| Query::Sequence {
        step,
        paths: target.tracked_paths(),
    };
    let step: Vec<_> = rest
        .iter()
        .copied()
        .filter(|word| !matches!(*word, "--no-edit" | "--edit" | "-e"))
        .collect();
    match step.as_slice() {
        ["--continue"] => return Plan::Queries(vec![state(RebaseStep::Remaining)]),
        ["--skip"] => {
            return Plan::Queries(vec![
                target.diff(vec!["HEAD".to_owned()]),
                state(RebaseStep::Remaining),
            ]);
        }
        ["--abort"] => return Plan::Queries(vec![state(RebaseStep::Abort)]),
        _ => {}
    }
    if widens(
        rest,
        &["--abort", "--continue", "--skip", "--stdin"],
        VALUED,
    ) {
        return Plan::Asks;
    }
    let words = operands(rest, VALUED).0;
    if words.is_empty() {
        return Plan::Asks;
    }
    let range = |word: &&str| word.contains("..") || word.starts_with('^');
    if widens(rest, &["-m", "--mainline"], VALUED) || words.iter().any(range) {
        return Plan::Unpredictable;
    }
    words
        .iter()
        .map(|word| {
            revision(word).map(|revision| target.diff(vec![format!("{revision}^"), revision]))
        })
        .collect::<Option<Vec<_>>>()
        .map_or(Plan::Asks, Plan::Queries)
}

/// A stash resets the working tree to `HEAD`, to the index with
/// `--keep-index`, and removes untracked files with `--include-untracked`.
/// `--all` also removes ignored files, which the path checks cover.
fn stash(target: &Target, options: &[&str]) -> Plan {
    let mut queries = vec![target.diff(vec!["HEAD".to_owned()])];
    if widens(options, &["-k", "--keep-index"], super::STASH_VALUES) {
        queries.push(target.diff(Vec::new()));
    }
    if widens(options, &["-u", "--include-untracked"], super::STASH_VALUES) {
        queries.push(Query::Untracked {
            paths: target.tracked_paths(),
        });
    }
    Plan::Queries(queries)
}

fn stash_restore(target: &Target, rest: &[&str]) -> Plan {
    let mut reference = None;
    for word in rest {
        if ["--index", "-q", "--quiet"].contains(word) {
            continue;
        }
        if word.starts_with('-') || reference.is_some() || word.is_empty() {
            return Plan::Asks;
        }
        // `git stash` interprets digits as a reflog index, whereas rev-list
        // can interpret the same word as an object ID. Never inspect that alias.
        if word.bytes().all(|byte| byte.is_ascii_digit()) {
            return Plan::Asks;
        }
        reference = Some(*word);
    }
    Plan::Queries(vec![Query::Stash {
        reference: reference.unwrap_or("refs/stash@{0}").to_owned(),
        paths: target.tracked_paths(),
    }])
}

/// `git clean` removes untracked files below its pathspecs or the folder it
/// runs in; with `-x` or `-X` ignored files too, which the path checks cover.
fn clean(target: &Target, rest: &[&str]) -> Plan {
    const VALUED: &[&str] = &["-e", "--exclude"];
    if has(rest, &["-n", "--dry-run"], VALUED) {
        return Plan::Leaves;
    }
    let reached = target.reached(&clean_specs(rest));
    if reached.is_empty() {
        Plan::Leaves
    } else {
        Plan::Queries(vec![Query::Untracked { paths: reached }])
    }
}

/// The pathspecs `git clean` removes below.
pub(super) fn clean_specs<'a>(rest: &[&'a str]) -> Vec<&'a str> {
    let words = operands(rest, &["-e", "--exclude"]).0;
    if words.is_empty() { vec!["."] } else { words }
}
