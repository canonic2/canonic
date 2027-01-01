//! Literal Git invocation parsing, named-path access, content reach and
//! protected writes. Historical footprints include missing worktree paths.
use super::{
    Access, Finding, Guard, OperationContext, Protection, absolute, classify, resolve_existing,
    strictest,
};
mod restoration;
mod writes;
use std::cell::OnceCell;
use std::path::{Path, PathBuf};
#[cfg(test)]
use writes::policy_files;
pub(super) use writes::{Patch, force_stage_paths};

/// Modeled index and repository writes whose named paths may be recorded.
const RECORDS: &[&str] = &["add", "commit"];
const READ_COMMANDS: &[&str] = &[
    "status",
    "diff",
    "log",
    "show",
    "blame",
    "ls-files",
    "check-ignore",
    "grep",
    "shortlog",
    "cat-file",
    // Prints object IDs; reads its operands unless it writes them as objects.
    "hash-object",
];
/// Subcommands whose output can include file contents.
const CONTENT: &[&str] = &[
    "show",
    "blame",
    "log",
    "whatchanged",
    "reflog",
    "diff",
    "diff-index",
    "diff-files",
    "diff-tree",
    "range-diff",
    "difftool",
    "stash",
    "status",
    "grep",
    "cat-file",
    "archive",
    "format-patch",
    "fast-export",
    "ls-files",
];
/// Recognized built-ins without a modeled file-content footprint. Unknown names
/// may be aliases or external Git commands and cannot use this exemption.
const OTHER_BUILTINS: &[&str] = &[
    "branch",
    "tag",
    "remote",
    "fetch",
    "push",
    "pull",
    "checkout",
    "switch",
    "restore",
    "reset",
    "clean",
    "merge",
    "rebase",
    "cherry-pick",
    "revert",
    // Merges in memory and updates or prints refs; never the working tree.
    "replay",
    "worktree",
    "init",
    "clone",
    "config",
    "version",
    "help",
    "rev-parse",
    "show-ref",
    "rev-list",
    "for-each-ref",
    "ls-tree",
    "ls-remote",
    "update-index",
    "update-ref",
    "symbolic-ref",
    "read-tree",
    "write-tree",
    "hash-object",
    "repack",
    "gc",
    "maintenance",
    "fsck",
    "prune",
    "bisect",
    "submodule",
    "notes",
    "rerere",
    "rm",
    "mv",
    "apply",
    "am",
    "bundle",
    "check-attr",
    "check-ref-format",
    "credential",
    "describe",
    "count-objects",
    "verify-commit",
    "verify-tag",
    "verify-pack",
    "merge-base",
    "interpret-trailers",
];
const VALUED_GLOBALS: &[&str] = &[
    "-C",
    "-c",
    "--git-dir",
    "--work-tree",
    "--namespace",
    "--config-env",
    "--super-prefix",
];
const FLAG_GLOBALS: &[&str] = &[
    "-P",
    "-p",
    "--no-pager",
    "--paginate",
    "--bare",
    "--literal-pathspecs",
    "--glob-pathspecs",
    "--noglob-pathspecs",
    "--icase-pathspecs",
    "--no-optional-locks",
    "--no-replace-objects",
    "--no-lazy-fetch",
    "--no-advice",
];
/// Options that may take their value as the next word, which is then never a
/// pathspec. Listing a flag here only widens the checked footprint.
const VALUED: &[&str] = &[
    "-n",
    "-S",
    "-G",
    "-O",
    "-I",
    "-e",
    "-f",
    "-A",
    "-B",
    "-C",
    "-m",
    "--author",
    "--committer",
    "--grep",
    "--file",
    "--regexp",
    "--since",
    "--since-as-filter",
    "--until",
    "--after",
    "--before",
    "--max-count",
    "--skip",
    "--min-parents",
    "--max-parents",
    "--output",
    "--src-prefix",
    "--dst-prefix",
    "--line-prefix",
    "--format",
    "--pretty",
    "--encoding",
    "--date",
    "--diff-filter",
    "--word-diff-regex",
    "--color-moved-ws",
    "--anchored",
    "--rotate-to",
    "--skip-to",
    "--find-object",
    "--exclude",
    "--decorate-refs",
    "--decorate-refs-exclude",
    "--max-depth",
    "--threads",
    "--remote",
    "--prefix",
    "--add-file",
    "--ignore-matching-lines",
    "--contents",
    "--inter-hunk-context",
    "--diff-algorithm",
    "--diff-merges",
    "--unified",
    "-U",
    "-M",
    "-l",
    "-X",
    // A flag for `ls-files` and `grep`, but `format-patch` and `archive` name a file.
    "-o",
];
/// Known no-value options, including optional values accepted only with `=`.
/// Anything outside this vocabulary keeps the complete output footprint.
const FLAGS: &[&str] = &[
    "--oneline",
    "--cached",
    "--staged",
    "--no-index",
    "--exit-code",
    "--relative",
    "--no-relative",
    "--text",
    "--ignore-space-change",
    "--ignore-all-space",
    "--ignore-space-at-eol",
    "--ignore-cr-at-eol",
    "--ignore-blank-lines",
    "--minimal",
    "--patience",
    "--histogram",
    "--no-ext-diff",
    "--textconv",
    "--no-textconv",
    "--no-renames",
    "--find-copies-harder",
    "--full-index",
    "--color",
    "--no-color",
    "--abbrev",
    "--no-abbrev",
    "--no-prefix",
    "--default-prefix",
    "--short",
    "--porcelain",
    "--branch",
    "--verbose",
    "--show-stash",
    "--ahead-behind",
    "--no-ahead-behind",
    "--untracked-files",
    "--ignored",
    "--column",
    "--no-column",
    "--stage",
    "--unmerged",
    "--resolve-undo",
    "--deleted",
    "--modified",
    "--others",
    "--exclude-standard",
    "--error-unmatch",
    "--full-name",
    "--deduplicate",
    "--eol",
    "--and",
    "--or",
    "--not",
    "--all-match",
    "--heading",
    "--break",
    "--graph",
    "--decorate",
    "--no-decorate",
    "--all",
    "--branches",
    "--tags",
    "--remotes",
    "--reverse",
    "--first-parent",
    "--merges",
    "--no-merges",
    "--topo-order",
    "--date-order",
    "--author-date-order",
    "--left-right",
    "--left-only",
    "--right-only",
    "--cherry-pick",
    "--cherry-mark",
    "--cherry",
    "--boundary",
    "--parents",
    "--children",
    "--follow",
    "--source",
    "--abbrev-commit",
    "--no-abbrev-commit",
    "--relative-date",
    "--walk-reflogs",
    "--no-walk",
    "--do-walk",
    "--ancestry-path",
    "--full-history",
    "--simplify-by-decoration",
    "--simplify-merges",
    "--show-pulls",
    "--dense",
    "--sparse",
    "--exclude-first-parent-only",
    "--show-linear-break",
    "--log-size",
    "--full-diff",
    "--show-signature",
    "--no-show-signature",
    "--notes",
    "--no-notes",
    "--show-notes",
    "--use-mailmap",
    "--mailmap",
    "--no-mailmap",
    "--invert-grep",
    "--regexp-ignore-case",
    "--basic-regexp",
    "--extended-regexp",
    "--fixed-strings",
    "--perl-regexp",
    "--pickaxe-regex",
    "--pickaxe-all",
    "--count",
    "--merge-base",
    "--find-renames",
    "--find-copies",
    "--renames",
    "--submodule",
    "--ignore-submodules",
    "--check",
    "--ws-error-highlight",
    "--indent-heuristic",
    "--no-indent-heuristic",
    "--ita-invisible-in-index",
    "--no-commit-id",
    "--root",
    "--directory",
    "--no-empty-directory",
    "--recurse-submodules",
    "--no-recurse-submodules",
    "--killed",
    "--line-number",
    "--files-with-matches",
    "--files-without-match",
    "--ignore-case",
    "--word-regexp",
    "--invert-match",
    "--untracked",
    "--no-exclude-standard",
    "--only-matching",
    "--no-filename",
    "--null",
    "--show-function",
    "--recursive",
    "--no-recursive",
];
/// Options that print patches.
const PATCH: &[&str] = &[
    "-p",
    "-u",
    "-W",
    "-c",
    "-m",
    "--patch",
    "--patch-with-stat",
    "--patch-with-raw",
    "--cc",
    "--dd",
    "--remerge-diff",
    "--diff-merges",
    "--unified",
    "--word-diff",
    "--color-words",
    "--function-context",
    "--binary",
    "--ext-diff",
];
/// Options that replace a default patch with names or statistics.
const SUMMARY: &[&str] = &[
    "-s",
    "--no-patch",
    "--stat",
    "--numstat",
    "--shortstat",
    "--dirstat",
    "--dirstat-by-file",
    "--summary",
    "--name-only",
    "--name-status",
    "--raw",
    "--compact-summary",
    "--quiet",
];
/// Short options whose remaining letters are an attached value.
const ATTACHED_SHORT: &str = "nSGOIMCBlX";
const OBJECT_TYPES: &[&str] = &["blob", "tree", "commit", "tag"];

/// Named-path access: listings and status name settings without printing them.
/// `context` is the project and Git's known working directory.
pub(super) fn access(arguments: &[&str], context: Option<(&Path, &Path)>) -> Access {
    let Some(invocation) = Invocation::parse(arguments) else {
        return Access::Write;
    };
    let verified = context.is_some_and(|(root, cwd)| {
        invocation
            .explicit_worktree(root, &invocation.base(cwd))
            .is_some()
    });
    if restoration::paths(&invocation, verified).is_some() {
        return Access::Restore;
    }
    if invocation.identity_lookup() {
        return Access::Metadata;
    }
    if invocation.execution_override
        || (invocation.elsewhere && invocation.explicit_layout().is_none())
        || !(READ_COMMANDS.contains(&invocation.subcommand)
            || (!invocation.elsewhere && RECORDS.contains(&invocation.subcommand)))
        || options(invocation.rest).any(|option| {
            let name = option_name(option);
            name.starts_with("--output") || (name.len() > 2 && "--output".starts_with(name))
        })
    {
        return Access::Write;
    }
    let rest = invocation.rest;
    match invocation.subcommand {
        "hash-object" if hash_only(rest) => Access::Read,
        "hash-object" => Access::Write,
        "diff" if invocation.diff_inspection() => Access::Diff,
        "diff" if invocation.no_index() => Access::Read,
        "status" if !verbose(rest) => Access::Metadata,
        "check-ignore" | "ls-files" => Access::Metadata,
        "add" | "commit" => Access::Index,
        _ => Access::GitContent,
    }
}

/// `git hash-object` that only computes the IDs of the files it names: no
/// `-w` storing them, and no path list read from input later.
fn hash_only(rest: &[&str]) -> bool {
    rest.iter().take_while(|word| **word != "--").all(|word| {
        !word.starts_with('-')
            || matches!(*word, "--no-filters" | "--literally")
            || word.starts_with("--path=")
            || word.starts_with("-t")
            || word.starts_with("--type=")
    })
}

/// Short option letters before `stop`, whose remaining letters are a value.
fn short_letters(rest: &[&str], stop: char) -> String {
    options(rest)
        .filter(|option| !option.starts_with("--"))
        .flat_map(|option| option[1..].chars().take_while(move |&c| c != stop))
        .collect()
}

/// Stage, unmerged and format listings print object IDs, which name contents.
fn object_ids(rest: &[&str]) -> bool {
    options(rest).any(|option| {
        ["--stage", "--unmerged", "--resolve-undo", "--format"].contains(&option_name(option))
    }) || short_letters(rest, 'x').contains(['s', 'u'])
}

/// Verbose status prints staged and, when repeated, unstaged changes.
fn verbose(rest: &[&str]) -> bool {
    options(rest).any(|option| option == "--verbose") || short_letters(rest, 'u').contains('v')
}

/// The strictest protection among content and writes, using one parsed invocation.
#[cfg(test)]
pub(super) fn footprint(
    arguments: &[&str],
    root: &Path,
    cwd: &Path,
    cwd_known: bool,
    guard: Guard<'_>,
) -> Finding {
    inspected(
        arguments,
        root,
        cwd,
        OperationContext::cwd(cwd_known),
        guard,
    )
    .finding
}

pub(super) fn inspected(
    arguments: &[&str],
    root: &Path,
    cwd: &Path,
    context: OperationContext,
    guard: Guard<'_>,
) -> super::Inspection {
    if matches!(arguments, ["--version" | "-v" | "--help" | "-h"]) {
        return super::Inspection::plain((Protection::None, None));
    }
    let Some(invocation) = Invocation::parse(arguments) else {
        // An unmodeled global option hides where the subcommand starts.
        return super::Inspection::plain(strictest(
            [Reach::opaque(root, guard), writes::unknown(arguments)].into_iter(),
        ));
    };
    let reach = invocation.reach(root, cwd, context, guard);
    let mut result = writes::inspect(&invocation, &reach);
    result.finding = strictest([content_of(&invocation, &reach), result.finding].into_iter());
    result
}

#[cfg(test)]
fn content(
    arguments: &[&str],
    root: &Path,
    cwd: &Path,
    cwd_known: bool,
    guard: Guard<'_>,
) -> Finding {
    let Some(invocation) = Invocation::parse(arguments) else {
        return Reach::opaque(root, guard);
    };
    content_of(
        &invocation,
        &invocation.reach(root, cwd, OperationContext::cwd(cwd_known), guard),
    )
}

fn content_of(invocation: &Invocation<'_>, reach: &Reach<'_>) -> Finding {
    // Auxiliary operands are content reads even for listings and filesystem
    // comparisons, whose output checks can return early.
    let auxiliary = strictest(
        parsed_options(invocation.rest, invocation.subcommand)
            .filter_map(|option| option.value)
            .filter(|(option, _)| {
                matches!(
                    (invocation.subcommand, *option),
                    ("grep", "-f" | "--file")
                        | ("blame", "--contents")
                        | ("ls-files", "-X" | "--exclude-from")
                        | ("diff", "-O")
                )
            })
            .map(|(_, value)| super::inspect_path(value, &reach.base, reach.guard, Access::Read)),
    );
    strictest([auxiliary, output_content(invocation, reach)].into_iter())
}

fn output_content(invocation: &Invocation<'_>, reach: &Reach<'_>) -> Finding {
    if invocation.subcommand == "diff"
        && let Some(reads) = filesystem_diff_reads(invocation, reach)
    {
        return strictest(
            std::iter::once(reads).chain(
                (invocation.execution_override || invocation.diff_driver())
                    .then(|| Reach::opaque(reach.root, reach.guard)),
            ),
        );
    }
    // Reviewing a diff is ordinary development, including when tracked agent
    // settings appear in it. Named state/cache paths and all output writes
    // retain their independent protections.
    if invocation.diff_inspection() && !reach.guard.denies_reads() {
        return (Protection::None, None);
    }
    if invocation.execution_override || invocation.diff_driver() {
        return Reach::opaque(reach.root, reach.guard);
    }
    if invocation.identity_lookup() {
        return (Protection::None, None);
    }
    let rest = invocation.rest;
    if CONTENT.contains(&invocation.subcommand)
        && parsed_options(rest, invocation.subcommand).any(|option| !option.known)
    {
        return reach.repository();
    }
    // `<rev>:<path>` and `:<path>` name one blob or tree that content
    // subcommands print; cat-file checks its own modes.
    let revisions =
        if CONTENT.contains(&invocation.subcommand) && invocation.subcommand != "cat-file" {
            revision_paths(reach, rest)
        } else {
            (Protection::None, None)
        };
    let patch_or_filter = patch(rest) || (reach.guard.denies_reads() && content_filter(rest));
    // Line ranges read file contents. When output or filtering uses contents,
    // rename following and expanded diffs can reach beyond a literal pathspec.
    if options(rest).any(|option| option.starts_with("-L"))
        || (patch_or_filter
            && options(rest).any(|option| {
                ["--full-diff", "--follow", "--find-copies-harder"].contains(&option)
            }))
    {
        return strictest([revisions, reach.repository()].into_iter());
    }
    let printed = match invocation.subcommand {
        "show" => show_content(reach, rest, patch_or_filter),
        "diff" | "range-diff" | "difftool" if patch_or_filter || !summary(rest) => {
            reach.scoped(&reach.pathspecs(rest, false), Scope::Repository)
        }
        "log" | "whatchanged" | "reflog" | "diff-index" | "diff-files" | "diff-tree"
            if patch_or_filter =>
        {
            reach.scoped(&reach.pathspecs(rest, false), Scope::Repository)
        }
        "stash" => match rest.split_first() {
            // stash.showPatch can turn a plain show into a patch.
            Some((&"show", rest)) if patch_or_filter || !summary(rest) => {
                reach.scoped(&reach.pathspecs(rest, false), Scope::Repository)
            }
            Some((&"list", _)) if patch_or_filter => reach.repository(),
            _ => (Protection::None, None),
        },
        "status" if verbose(rest) => reach.scoped(&reach.pathspecs(rest, false), Scope::Repository),
        "ls-files"
            if object_ids(rest)
                && reach.guard.project_reads.is_none_or(|reads| {
                    !reads.readable(reach.read_worktree().unwrap_or(&reach.base))
                }) =>
        {
            reach.scoped(&reach.pathspecs(rest, false), Scope::Folder)
        }
        "grep" => reach.scoped(&reach.pathspecs(rest, true), Scope::Folder),
        "blame" => reach.scoped(&reach.pathspecs(rest, false), Scope::Repository),
        "cat-file" => cat_file(reach, rest),
        "archive" => archive_content(reach, rest),
        "format-patch" | "fast-export" => {
            reach.scoped(&reach.pathspecs(rest, false), Scope::Repository)
        }
        name if CONTENT.contains(&name)
            || RECORDS.contains(&name)
            || READ_COMMANDS.contains(&name)
            || OTHER_BUILTINS.contains(&name) =>
        {
            (Protection::None, None)
        }
        _ => Reach::opaque(reach.root, reach.guard),
    };
    strictest([revisions, printed].into_iter())
}

fn show_content(reach: &Reach<'_>, rest: &[&str], patch_or_filter: bool) -> Finding {
    let revisions: Vec<&str> = before_separator(rest)
        .filter(|word| !word.starts_with('-'))
        .collect();
    // A literal object ID can name a blob, whatever the options and pathspecs.
    // IDs Git resolves to commits print commit patches, checked below.
    let ids: Vec<&str> = revisions
        .iter()
        .copied()
        .filter(|word| object_id(word))
        .collect();
    let commits = ids.is_empty()
        || (reach.known && reach.filesystem_known && writes::all_commits(&reach.base, &ids));
    if !commits
        || (reach.guard.denies_reads()
            && revisions
                .iter()
                .any(|word| *word != "HEAD" && revision_path(word).is_none()))
    {
        return reach.repository();
    }
    // The caller checks revision paths separately. They print blobs or trees
    // without reaching a commit patch.
    if (!revisions.is_empty() && revisions.iter().all(|word| revision_path(word).is_some()))
        || (!patch_or_filter && summary(rest))
    {
        return (Protection::None, None);
    }
    reach.scoped(&reach.pathspecs(rest, false), Scope::Repository)
}

/// `git archive <tree-ish> [<path>...]` packs the tree, limited to the paths
/// that follow it; Git reads every word after the tree-ish as a path. A
/// `<rev>:<path>` tree-ish packs only that folder of the repository.
fn archive_content(reach: &Reach<'_>, rest: &[&str]) -> Finding {
    // `--add-file` packs a working-tree file the scope below does not name.
    if rest
        .iter()
        .take_while(|word| **word != "--")
        .any(|word| word.starts_with("--add-file"))
    {
        return reach.repository();
    }
    let operands = known_operands(rest).unwrap_or_default();
    let Some((&tree, paths)) = operands.split_first() else {
        return reach.repository();
    };
    let Some(folder) = revision_path(tree) else {
        return reach.scoped(paths, Scope::Repository);
    };
    if folder.starts_with("./") || folder.starts_with("../") {
        return reach.repository();
    }
    if paths.is_empty() {
        return reach.revision_tree(folder, tree);
    }
    strictest(
        paths.iter().map(|path| {
            reach.revision_tree(&format!("{}/{path}", folder.trim_end_matches('/')), tree)
        }),
    )
}

/// Every operand before or after `--`, skipping option values; None when an
/// option's arity is unknown, so a value could be read as an operand.
fn known_operands<'a>(rest: &[&'a str]) -> Option<Vec<&'a str>> {
    let mut words = rest.iter().copied();
    let mut operands = Vec::new();
    while let Some(word) = words.next() {
        if word == "--" {
            operands.extend(words);
            break;
        }
        if word.starts_with('-') && word.len() > 1 {
            if consumes_next(word)? {
                words.next();
            }
        } else {
            operands.push(word);
        }
    }
    Some(operands)
}

fn filesystem_diff_reads(invocation: &Invocation<'_>, reach: &Reach<'_>) -> Option<Finding> {
    let operands = diff_operands(invocation.rest);
    let explicit = invocation.no_index();
    if !explicit && operands.len() < 2 {
        return None;
    }
    let reads = strictest(operands.iter().map(|word| {
        let path = resolved(word, &reach.base);
        let directory = path.is_dir();
        if directory
            && reach
                .guard
                .project_reads
                .is_none_or(|reads| !reads.readable(&path))
        {
            (Protection::Blocked, Some((*word).to_owned()))
        } else {
            strictest(
                [
                    super::denied_target(word, &reach.base, reach.guard, directory),
                    super::inspect_path(word, &reach.base, reach.guard, Access::Read),
                ]
                .into_iter(),
            )
        }
    }));
    // When both interpretations pass the read check, keep ordinary inspection
    // free of repository subprocesses.
    (explicit
        || (reads.0 != Protection::None
            && reach.read_worktree().is_none_or(|root| {
                operands
                    .iter()
                    .any(|word| !resolved(word, &reach.base).starts_with(root))
            })))
    .then_some(reads)
}

/// Content modes print each named object; type, size and existence checks do not.
fn cat_file(reach: &Reach<'_>, rest: &[&str]) -> Finding {
    let objects: Vec<&str> = rest
        .iter()
        .copied()
        .filter(|word| !word.starts_with('-'))
        .collect();
    if options(rest).any(|o| o.starts_with("--batch") && !o.starts_with("--batch-check")) {
        return reach.repository();
    }
    let content = options(rest).any(|o| ["-p", "--textconv", "--filters"].contains(&o))
        || objects
            .first()
            .is_some_and(|word| OBJECT_TYPES.contains(word));
    if !content {
        return (Protection::None, None);
    }
    // Revision paths are checked by name; any other object can be a blob.
    if objects
        .iter()
        .any(|word| !OBJECT_TYPES.contains(word) && revision_path(word).is_none())
    {
        reach.repository()
    } else {
        revision_paths(reach, rest)
    }
}

fn revision_paths(reach: &Reach<'_>, rest: &[&str]) -> Finding {
    strictest(
        before_separator(rest)
            .filter(|word| !word.starts_with('-'))
            .filter_map(|word| revision_path(word).map(|path| reach.revision_named(path, word))),
    )
}

#[expect(
    clippy::struct_excessive_bools,
    reason = "independent facts about one parsed command line"
)]
struct Invocation<'a> {
    arguments: &'a [&'a str],
    subcommand: &'a str,
    rest: &'a [&'a str],
    directories: Vec<&'a str>,
    elsewhere: bool,
    execution_override: bool,
    /// Only directory and output globals leave fixed Git inspection equivalent.
    ordinary: bool,
    /// Like `ordinary`, also admitting `--git-dir` and `--work-tree`, which
    /// inspection can repeat when they name a verified layout.
    layout_ordinary: bool,
    layout: Layout<'a>,
}

#[derive(Default)]
struct Layout<'a> {
    git_dir: Option<&'a str>,
    work_tree: Option<&'a str>,
    unverified: bool,
}

impl<'a> Layout<'a> {
    /// Repeating either half of an explicit layout leaves its scope unverified.
    fn record(&mut self, name: &str, value: &'a str) {
        let slot = match name {
            "--git-dir" => &mut self.git_dir,
            "--work-tree" => &mut self.work_tree,
            _ => return,
        };
        self.unverified |= slot.replace(value).is_some();
    }
}

impl<'a> Invocation<'a> {
    fn explicit_layout(&self) -> Option<(&'a str, &'a str)> {
        let (git_dir, work_tree) = self.layout.git_dir.zip(self.layout.work_tree)?;
        (!self.layout.unverified && !git_dir.is_empty() && !work_tree.is_empty())
            .then_some((git_dir, work_tree))
    }

    /// Whether inspection can repeat this invocation's globals, given whether
    /// its explicit layout names a verified repository and worktree.
    fn ordinary_with(&self, verified_layout: bool) -> bool {
        self.ordinary || (self.layout_ordinary && verified_layout)
    }

    fn identity_lookup(&self) -> bool {
        !self.execution_override
            && !self.layout.unverified
            && self.subcommand == "var"
            && matches!(self.rest, ["GIT_AUTHOR_IDENT" | "GIT_COMMITTER_IDENT"])
    }

    fn no_index(&self) -> bool {
        options(self.rest).any(|option| long_prefix(option, "--no-index"))
    }

    fn diff_driver(&self) -> bool {
        options(self.rest).any(|option| {
            let name = option_name(option);
            (name.starts_with("--ext") && "--ext-diff".starts_with(name))
                || (name.starts_with("--textc") && "--textconv".starts_with(name))
        })
    }

    fn diff_inspection(&self) -> bool {
        self.subcommand == "diff"
            && !self.execution_override
            && !self.elsewhere
            && !self.no_index()
            && !self.diff_driver()
    }

    /// Interpret global options once, retaining directory changes in Git order.
    fn parse(arguments: &'a [&'a str]) -> Option<Self> {
        let mut directories = Vec::new();
        let mut elsewhere = false;
        let mut execution_override = false;
        let mut ordinary = true;
        let mut layout = Layout::default();
        let mut index = 0;
        loop {
            let word = *arguments.get(index)?;
            let name = option_name(word);
            if word == "-C" {
                directories.push(*arguments.get(index + 1)?);
                index += 2;
            } else if word == "-c" || word == "--config-env" {
                let config = arguments.get(index + 1)?;
                let repository = overrides_repository(config);
                execution_override |= overrides_execution(config);
                elsewhere |= repository;
                layout.unverified |= repository;
                ordinary &= word == "-c" && crate::location::git_noop_editor(config);
                index += 2;
            } else if let Some(config) = word.strip_prefix("--config-env=") {
                let repository = overrides_repository(config);
                execution_override |= overrides_execution(config);
                elsewhere |= repository;
                layout.unverified |= repository;
                ordinary = false;
                index += 1;
            } else if VALUED_GLOBALS.contains(&word) {
                let value = *arguments.get(index + 1)?;
                layout.record(word, value);
                let relocates = ["--git-dir", "--work-tree"].contains(&word);
                elsewhere |= relocates;
                ordinary &= relocates;
                index += 2;
            } else if (name != word && VALUED_GLOBALS.contains(&name))
                || FLAG_GLOBALS.contains(&word)
                || name == "--exec-path"
            {
                let relocates = name != word && ["--git-dir", "--work-tree"].contains(&name);
                elsewhere |= relocates;
                elsewhere |= word == "--bare";
                if let Some((_, value)) = word.split_once('=') {
                    layout.record(name, value);
                }
                layout.unverified |=
                    matches!(name, "--bare" | "--glob-pathspecs" | "--icase-pathspecs");
                execution_override |= name == "--exec-path";
                ordinary &= relocates
                    || [
                        "--no-pager",
                        "-P",
                        "-p",
                        "--paginate",
                        "--no-optional-locks",
                        "--no-advice",
                    ]
                    .contains(&word);
                index += 1;
            } else if word.starts_with('-') {
                return None;
            } else {
                let relocated = layout.git_dir.is_some() || layout.work_tree.is_some();
                return Some(Self {
                    arguments,
                    subcommand: word,
                    rest: &arguments[index + 1..],
                    directories,
                    elsewhere,
                    execution_override,
                    ordinary: ordinary && !relocated,
                    layout_ordinary: ordinary,
                    layout,
                });
            }
        }
    }

    fn reach<'g>(
        &self,
        root: &'g Path,
        cwd: &Path,
        context: OperationContext,
        guard: Guard<'g>,
    ) -> Reach<'g> {
        let base = self.base(cwd);
        let (explicit_git_dir, explicit_worktree) = context
            .cwd_known
            .then(|| self.explicit_worktree(root, &base))
            .flatten()
            .unzip();
        Reach {
            root,
            base,
            guard,
            known: context.cwd_known && !self.elsewhere,
            filesystem_known: context.filesystem_known,
            root_query: self.ordinary_with(explicit_worktree.is_some()),
            worktree: OnceCell::new(),
            explicit_git_dir,
            explicit_worktree,
            scope_known: !self.layout.unverified && !self.execution_override,
        }
    }

    /// The repository and worktree named by one `--git-dir` and one
    /// `--work-tree` inside the project, or inside one verified Hub checkout
    /// of it, that contains Git's working directory.
    fn explicit_worktree(&self, root: &Path, base: &Path) -> Option<(PathBuf, PathBuf)> {
        if self.execution_override {
            return None;
        }
        let (metadata, tree) = self.explicit_layout()?;
        let git_dir = resolved(metadata, base);
        let worktree = resolved(tree, base);
        let inside = |folder: &Path| git_dir.starts_with(folder) && worktree.starts_with(folder);
        let located = inside(root)
            || crate::agents::hub_workspace::ManagedRoots::new(root)
                .holding(root, &worktree)
                .any(inside);
        (located && base.starts_with(&worktree)).then_some((git_dir, worktree))
    }

    /// Git's working directory after `-C`.
    fn base(&self, cwd: &Path) -> PathBuf {
        self.directories
            .iter()
            .filter(|path| !path.is_empty())
            .fold(cwd.to_path_buf(), |base, directory| {
                resolved(directory, &base)
            })
    }
}

fn overrides_execution(config: &str) -> bool {
    let key = config
        .split('=')
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase();
    // A merge driver runs for merges inside merge, rebase, cherry-pick,
    // revert, pull and replay.
    key.starts_with("alias.")
        || (key.starts_with("merge.") && key.ends_with(".driver"))
        || ["core.pager", "diff.external"].contains(&key.as_str())
}

fn overrides_repository(config: &str) -> bool {
    let key = config
        .split('=')
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase();
    key.starts_with("include.")
        || key.starts_with("includeif.")
        || [
            "core.worktree",
            "core.bare",
            "core.repositoryformatversion",
            "extensions.worktreeconfig",
            "extensions.objectformat",
        ]
        .contains(&key.as_str())
}

/// What a footprint without pathspecs covers.
#[derive(Clone, Copy)]
enum Scope {
    /// The whole repository, as for patches.
    Repository,
    /// The folder Git runs in and below, as for `git grep`.
    Folder,
}

/// The read exclusions and relocated working files a Git footprint can reach.
#[expect(
    clippy::struct_excessive_bools,
    reason = "independent facts about one Git reach"
)]
struct Reach<'a> {
    root: &'a Path,
    base: PathBuf,
    guard: Guard<'a>,
    /// Whether `base` is where Git runs and finds its repository.
    known: bool,
    /// Whether no earlier or concurrent operation in this request can mutate
    /// files, refs or repository state before this command runs.
    filesystem_known: bool,
    /// Whether the submitted globals permit literal top-pathspec narrowing.
    root_query: bool,
    worktree: OnceCell<Option<PathBuf>>,
    /// Set with `explicit_worktree` for a verified `--git-dir`/`--work-tree` pair.
    explicit_git_dir: Option<PathBuf>,
    explicit_worktree: Option<PathBuf>,
    scope_known: bool,
}

impl Reach<'_> {
    /// An unverified reach may print anything the project's read exclusions
    /// cover, or an agent configuration folder relocated into the project.
    fn opaque(root: &Path, guard: Guard<'_>) -> Finding {
        // Project read access applies only to a verified reach.
        let outside = Guard {
            project_reads: None,
            wildcards_expanded: false,
            ..guard
        };
        let root = resolve_existing(root);
        strictest(std::iter::once(super::unverified_read(guard)).chain(
            Self::relocated(&root, guard).map(|path| {
                (
                    classify(path, outside, Access::GitContent),
                    Some(path.to_string_lossy().into_owned()),
                )
            }),
        ))
    }

    fn worktree(&self) -> Option<&Path> {
        if !self.known {
            return None;
        }
        self.worktree
            .get_or_init(|| writes::worktree_root(&self.base))
            .as_deref()
    }

    fn read_worktree(&self) -> Option<&Path> {
        self.explicit_worktree
            .as_deref()
            .or_else(|| self.worktree())
    }

    /// The verified explicit repository and worktree inspection Git must name.
    fn explicit_layout(&self) -> Option<(&Path, &Path)> {
        self.explicit_git_dir
            .as_deref()
            .zip(self.explicit_worktree.as_deref())
    }

    /// Literal pathspecs use Git's cwd, or the discovered worktree for top magic.
    fn path(&self, spec: &str) -> Option<PathBuf> {
        self.literal_path(spec).map(|path| resolved("", &path))
    }

    /// Keep the submitted spelling too: a settings symlink remains settings.
    fn literal_path(&self, spec: &str) -> Option<PathBuf> {
        if !(self.known || self.explicit_worktree.is_some()) || spec.contains(['*', '?', '[']) {
            return None;
        }
        if let Some(short) = spec.strip_prefix(":/")
            && short
                .as_bytes()
                .first()
                .is_some_and(|byte| !byte.is_ascii_alphanumeric() && !b"._-".contains(byte))
        {
            return None;
        }
        if let Some(top) = spec
            .strip_prefix(":/")
            .or_else(|| spec.strip_prefix(":(top)"))
        {
            if !self.root_query || Path::new(top).is_absolute() {
                return None;
            }
            return Some(super::submitted_path(top, self.read_worktree()?));
        }
        (!spec.starts_with(':')).then(|| super::submitted_path(spec, &self.base))
    }

    /// Read exclusions and agent configuration folders at or below `folder`.
    fn below(&self, folder: &Path) -> Finding {
        if !self.known && self.explicit_worktree.is_none() {
            return Self::opaque(self.root, self.guard);
        }
        self.under(folder)
    }

    fn under(&self, folder: &Path) -> Finding {
        let folder = resolve_existing(folder);
        let relocated = Self::relocated(&folder, self.guard)
            .map(|path| self.named_path(path, &path.to_string_lossy()));
        strictest(std::iter::once(super::denied_read(&folder, self.guard, true)).chain(relocated))
    }

    /// Agent configuration folders the environment relocated into `folder`.
    fn relocated<'a>(folder: &'a Path, guard: Guard<'a>) -> impl Iterator<Item = &'a PathBuf> {
        guard.agent_homes().filter(move |path| {
            path.starts_with(folder) || resolve_existing(path).starts_with(folder)
        })
    }

    /// Read exclusions in Git's actual repository, with conservative fallback on failure.
    fn repository(&self) -> Finding {
        if let Some(worktree) = self.read_worktree() {
            return self.under(worktree);
        }
        Self::opaque(self.root, self.guard)
    }

    /// A path the command names, by its own protection.
    fn named(&self, path: &str, submitted: &str) -> Finding {
        self.named_path(&super::submitted_path(path, &self.base), submitted)
    }

    fn named_path(&self, path: &Path, submitted: &str) -> Finding {
        let lexical = absolute("", path);
        let resolved = resolved("", path);
        strictest([&lexical, &resolved].into_iter().flat_map(|path| {
            [
                super::denied_read(path, self.guard, true),
                (
                    classify(path, self.guard, Access::GitContent),
                    Some(submitted.to_owned()),
                ),
            ]
        }))
    }

    /// Revision literals are rooted at the repository, except explicit cwd-relative paths.
    fn revision_named(&self, path: &str, submitted: &str) -> Finding {
        if !self.known && self.explicit_worktree.is_none() {
            return Self::opaque(self.root, self.guard);
        }
        if path.is_empty() {
            return self.repository();
        }
        if path.starts_with("./") || path.starts_with("../") {
            return self.named(path, submitted);
        }
        let worktree = self.read_worktree();
        if worktree.is_none()
            && !resolve_existing(&self.base).starts_with(resolve_existing(self.root))
        {
            return self.repository();
        }
        self.named_path(
            &super::submitted_path(path, worktree.unwrap_or(self.root)),
            submitted,
        )
    }

    /// A revision's folder and everything below it, rooted like
    /// [`Self::revision_named`].
    fn revision_tree(&self, path: &str, submitted: &str) -> Finding {
        let below = match self.read_worktree() {
            Some(root) => self.below(&resolved(path, root)),
            None => self.repository(),
        };
        strictest([self.revision_named(path, submitted), below].into_iter())
    }

    fn scoped(&self, pathspecs: &[&str], scope: Scope) -> Finding {
        if pathspecs.is_empty() {
            return match scope {
                Scope::Repository => self.repository(),
                Scope::Folder => self.below(&self.base),
            };
        }
        strictest(pathspecs.iter().map(|spec| {
            match self.content_path(spec) {
                Some(path) => strictest(
                    [
                        self.named_path(&path, spec),
                        self.below(&resolved("", &path)),
                    ]
                    .into_iter(),
                ),
                None => self.repository(),
            }
        }))
    }

    fn content_path(&self, spec: &str) -> Option<PathBuf> {
        if !self.scope_known {
            return None;
        }
        if let Some(path) = spec.strip_prefix(":(top,literal)") {
            return Some(super::submitted_path(path, self.read_worktree()?));
        }
        if let Some(worktree) = &self.explicit_worktree {
            if spec.contains(['*', '?', '[']) {
                return None;
            }
            if let Some(path) = spec.strip_prefix(":(top)") {
                return Some(super::submitted_path(path, worktree));
            }
            return (!spec.starts_with(':')).then(|| super::submitted_path(spec, &self.base));
        }
        self.literal_path(spec)
    }

    fn pathspecs<'a>(&self, rest: &[&'a str], pattern_first: bool) -> Vec<&'a str> {
        pathspecs(
            rest,
            &self.base,
            pattern_first,
            self.guard.denies_reads() || !self.filesystem_known,
        )
    }
}

/// Resolve links before cleaning `..`, including nonexistent leaf destinations.
fn resolved(path: &str, base: &Path) -> PathBuf {
    absolute("", &resolve_existing(&super::submitted_path(path, base)))
}

/// Pathspecs Git is sure to use: every word after `--`, and earlier words that
/// name existing paths after options whose arity is known. An unknown option
/// prevents narrowing, including a `--` that it might consume as a value. A
/// `git grep` pattern comes first unless `-e` or `-f` gives it.
fn pathspecs<'a>(
    rest: &[&'a str],
    base: &Path,
    pattern_first: bool,
    separator_required: bool,
) -> Vec<&'a str> {
    let mut specs = Vec::new();
    let mut pattern = pattern_first
        && !options(rest).any(|o| {
            ["-e", "-f", "--regexp", "--file"].contains(&option_name(o))
                || (!o.starts_with("--") && o[1..].starts_with(['e', 'f']))
        });
    let mut words = rest.iter().copied().peekable();
    let mut value_next = false;
    while let Some(word) = words.next() {
        if std::mem::take(&mut value_next) {
            continue;
        }
        if word == "--" {
            specs.extend(words);
            break;
        }
        if word.starts_with('-') && word.len() > 1 {
            let Some(next) = consumes_next(word) else {
                return Vec::new();
            };
            value_next = next;
            continue;
        }
        if std::mem::take(&mut pattern) {
            continue;
        }
        if !separator_required && absolute(word, base).symlink_metadata().is_ok() {
            specs.push(word);
        }
    }
    specs
}

/// The path of `<rev>:<path>`, `:<path>` or `:<stage>:<path>`. `:/<text>`
/// names a commit by its message, and options are not revisions.
fn revision_path(word: &str) -> Option<&str> {
    if word.starts_with(":/") {
        return None;
    }
    if let Some(index) = word.strip_prefix(':') {
        return Some(
            index
                .strip_prefix(['0', '1', '2', '3'])
                .and_then(|rest| rest.strip_prefix(':'))
                .unwrap_or(index),
        );
    }
    // The first colon outside `@{...}` reflog selectors ends the revision.
    let mut depth = 0_usize;
    for (index, c) in word.char_indices() {
        match c {
            '{' => depth += 1,
            '}' => depth = depth.saturating_sub(1),
            ':' if depth == 0 => return Some(&word[index + 1..]),
            _ => {}
        }
    }
    None
}

/// A literal abbreviated or full object ID, optionally peeled.
fn object_id(word: &str) -> bool {
    let id = word.split('^').next().unwrap_or(word);
    (4..=64).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_hexdigit())
}

fn before_separator<'a>(rest: &'a [&'a str]) -> impl Iterator<Item = &'a str> + 'a {
    rest.iter().copied().take_while(|word| *word != "--")
}

fn options<'a>(rest: &'a [&'a str]) -> impl Iterator<Item = &'a str> + 'a {
    parsed_options(rest, "").map(|option| option.word)
}

struct ParsedOption<'a> {
    word: &'a str,
    known: bool,
    value: Option<(&'a str, &'a str)>,
}

enum OptionArgument<'a> {
    Flag,
    Next(&'a str),
    Attached(&'a str, &'a str),
}

fn parsed_options<'a>(
    rest: &'a [&'a str],
    subcommand: &'a str,
) -> impl Iterator<Item = ParsedOption<'a>> + 'a {
    let mut words = rest.iter().copied();
    let mut ended = false;
    std::iter::from_fn(move || {
        if ended {
            return None;
        }
        while let Some(word) = words.next() {
            if word == "--" {
                ended = true;
                return None;
            }
            if word.starts_with('-') && word.len() > 1 {
                let argument = option_argument(word, subcommand);
                let known = argument.is_some();
                let value = match argument {
                    Some(OptionArgument::Next(name)) => words.next().map(|value| (name, value)),
                    Some(OptionArgument::Attached(name, value)) => Some((name, value)),
                    Some(OptionArgument::Flag) | None => None,
                };
                return Some(ParsedOption { word, known, value });
            }
        }
        None
    })
}

/// Whether this spelling consumes the next word; `None` means unknown arity.
fn consumes_next(option: &str) -> Option<bool> {
    option_argument(option, "").map(|argument| matches!(argument, OptionArgument::Next(_)))
}

fn option_argument<'a>(option: &'a str, subcommand: &str) -> Option<OptionArgument<'a>> {
    if option.starts_with("--") {
        let name = option_name(option);
        if subcommand == "ls-files" {
            if matches!(name, "--debug" | "--no-debug") {
                return Some(OptionArgument::Flag);
            }
            if name.starts_with("--exclude-f") && "--exclude-from".starts_with(name) {
                return Some(long_argument("--exclude-from", option));
            }
        }
        if VALUED.contains(&name) {
            return Some(long_argument(name, option));
        }
        return (FLAGS.contains(&name) || PATCH.contains(&name) || SUMMARY.contains(&name))
            .then_some(OptionArgument::Flag);
    }
    // `-<n>` limits the commit count.
    if option[1..].bytes().all(|b| b.is_ascii_digit()) {
        return Some(OptionArgument::Flag);
    }
    for (index, letter) in option.char_indices().skip(1) {
        let end = index + letter.len_utf8();
        let valued = if subcommand == "ls-files" {
            match letter {
                'X' => Some("-X"),
                'x' => Some("-x"),
                'z' | 't' | 'v' | 'f' | 'c' | 'd' | 'm' | 'o' | 'i' | 's' | 'k' | 'u' => continue,
                _ => return None,
            }
        } else {
            // These grep flags do not consume the following pattern-file option.
            if subcommand == "grep" && "nIo".contains(letter) {
                continue;
            }
            VALUED
                .iter()
                .copied()
                .find(|value| value.len() == 2 && value.ends_with(letter))
        };
        if let Some(name) = valued {
            return Some(if end == option.len() {
                OptionArgument::Next(name)
            } else {
                OptionArgument::Attached(name, &option[end..])
            });
        }
        if !"puWcswbzaqvRiEFHPtrgdDhk".contains(letter) {
            return None;
        }
    }
    Some(OptionArgument::Flag)
}

fn long_argument<'a>(name: &'a str, option: &'a str) -> OptionArgument<'a> {
    option
        .split_once('=')
        .map_or(OptionArgument::Next(name), |(_, value)| {
            OptionArgument::Attached(name, value)
        })
}

fn option_name(option: &str) -> &str {
    option.split_once('=').map_or(option, |(name, _)| name)
}

fn long_prefix(option: &str, flag: &str) -> bool {
    let name = option_name(option);
    name.len() > 2 && flag.starts_with(name)
}

fn diff_operands<'a>(rest: &'a [&'a str]) -> Vec<&'a str> {
    let mut words = rest.iter().copied();
    let mut operands = Vec::new();
    while let Some(word) = words.next() {
        if word == "--" {
            operands.extend(words);
            break;
        }
        if word.starts_with('-') && word.len() > 1 {
            if consumes_next(word) == Some(true) {
                words.next();
            }
        } else {
            operands.push(word);
        }
    }
    operands
}

fn patch(rest: &[&str]) -> bool {
    options(rest).any(|option| {
        PATCH.contains(&option_name(option))
            || option.starts_with("-U")
            || (!option.starts_with("--")
                && !option[1..].starts_with(|c| ATTACHED_SHORT.contains(c))
                && option[1..].contains(['p', 'u', 'W']))
    })
}

fn content_filter(rest: &[&str]) -> bool {
    options(rest).any(|option| {
        ["-S", "-G", "-I", "--ignore-matching-lines", "--check"]
            .iter()
            .any(|prefix| option.starts_with(prefix))
    })
}

fn summary(rest: &[&str]) -> bool {
    options(rest).any(|option| SUMMARY.contains(&option_name(option)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::enforcement::protocol::native_gate::paths::ProjectReads;

    fn read_guard<'a>(reads: &'a ProjectReads<'a>) -> Guard<'a> {
        Guard {
            cache: None,
            working_files: None,
            project_reads: Some(reads),
            wildcards_expanded: false,
        }
    }

    #[test]
    fn project_git_content_requires_verified_layout_for_default_open() {
        let fixture = assert_fs::TempDir::new().unwrap();
        let fixture = fixture.path().canonicalize().unwrap();
        let root = fixture.join("project");
        let outside = fixture.join("other");
        for tree in [&root, &outside] {
            std::fs::create_dir_all(tree).unwrap();
            assert!(
                crate::test_support::git()
                    .current_dir(tree)
                    .args(["init", "-q"])
                    .status()
                    .unwrap()
                    .success()
            );
        }
        let reads = ProjectReads::new(&root, &[]);
        let guard = read_guard(&reads);
        let project_dir = root.join(".git");
        let other_dir = outside.join(".git");
        // Another repository's content is a location-policy question; no
        // fixed protection covers its agent settings files.
        for (git_dir, worktree, expected) in [
            (&project_dir, &root, Protection::None),
            (&other_dir, &outside, Protection::None),
        ] {
            let layout = [
                "--git-dir",
                git_dir.to_str().unwrap(),
                "--work-tree",
                worktree.to_str().unwrap(),
            ];
            for args in [["show", "HEAD"], ["grep", "needle"]] {
                let command = [&layout[..], &args].concat();
                assert_eq!(footprint(&command, &root, &root, true, guard).0, expected);
            }
            let metadata = [&layout[..], &["log", "--oneline"]].concat();
            assert_eq!(
                footprint(&metadata, &root, &root, true, guard).0,
                Protection::None
            );
        }
    }

    #[test]
    fn git_index_metadata_checks_exclude_files() {
        let root = assert_fs::TempDir::new().unwrap();
        let root = root.path().canonicalize().unwrap();
        let denied = ["excluded.txt".to_owned()];
        let reads = ProjectReads::new(&root, &denied);
        let guard = read_guard(&reads);
        for args in [
            &["ls-files", "-o", "-X", "excluded.txt"][..],
            &["ls-files", "-oXexcluded.txt"],
            &["ls-files", "-o", "--exclude-from", "excluded.txt"],
            &["ls-files", "-o", "--exclude-from=excluded.txt"],
        ] {
            assert_eq!(
                footprint(args, &root, &root, true, guard).0,
                Protection::DeniedRead,
                "{args:?}"
            );
        }
        let args = ["ls-files", "-o", "-X", "permitted.txt"];
        assert_eq!(
            footprint(&args, &root, &root, true, guard).0,
            Protection::None
        );
    }

    #[test]
    fn git_diff_checks_order_files_for_metadata_and_filesystem_comparisons() {
        let root = assert_fs::TempDir::new().unwrap();
        let root = root.path().canonicalize().unwrap();
        let denied = ["order.txt".to_owned()];
        let reads = ProjectReads::new(&root, &denied);
        let guard = read_guard(&reads);
        for args in [
            &["diff", "--name-only", "-Oorder.txt"][..],
            &["diff", "--name-only", "-O", "order.txt"],
            &["diff", "--no-index", "-Oorder.txt", "left", "right"],
            &["diff", "--no-index", "-pOorder.txt", "left", "right"],
        ] {
            assert_eq!(
                footprint(args, &root, &root, true, guard).0,
                Protection::DeniedRead,
                "{args:?}"
            );
        }
        let args = ["diff", "--name-only", "-Opermitted.txt"];
        assert_eq!(
            footprint(&args, &root, &root, true, guard).0,
            Protection::None
        );
    }

    #[test]
    fn git_index_debug_is_metadata_with_project_exclusions() {
        let root = assert_fs::TempDir::new().unwrap();
        let root = root.path().canonicalize().unwrap();
        let denied = ["excluded.txt".to_owned()];
        let reads = ProjectReads::new(&root, &denied);
        let guard = read_guard(&reads);
        let args = ["ls-files", "--debug"];
        assert_eq!(
            footprint(&args, &root, &root, true, guard).0,
            Protection::None
        );
    }

    #[test]
    fn git_global_options_match_real_git_directory_syntax() {
        let root = assert_fs::TempDir::new().unwrap();
        std::fs::create_dir(root.path().join("src")).unwrap();
        for arguments in [
            ["-C", "src", "--version"].as_slice(),
            ["-c", "acme.setting=value", "--version"].as_slice(),
        ] {
            let output = crate::test_support::git()
                .current_dir(root.path())
                .args(arguments)
                .output()
                .unwrap();
            assert!(output.status.success(), "{arguments:?}: {output:?}");
        }
        for argument in ["-Csrc", "-cacme.setting=value"] {
            let output = crate::test_support::git()
                .current_dir(root.path())
                .args([argument, "--version"])
                .output()
                .unwrap();
            println!(
                "{argument}: success={} {}",
                output.status.success(),
                String::from_utf8_lossy(&output.stderr)
            );
            assert!(
                !output.status.success(),
                "attached global unexpectedly accepted: {output:?}"
            );
            assert!(Invocation::parse(&[argument, "show", "HEAD"]).is_none());
        }
    }

    #[test]
    fn git_global_options_preserve_named_path_access() {
        for arguments in [
            &["-C", "src", "show", "HEAD", "--", ".shield/config.yml"][..],
            &["-C", "/acme", "-C", "src", "show", "HEAD"],
            &["--no-pager", "-C", "src", "-C", "..", "show", "HEAD"],
            &["-c", "color.ui=never", "show", "HEAD"],
            &["--config-env=color.ui=ACME_COLOR", "show", "HEAD"],
        ] {
            assert!(
                access(arguments, None) == Access::GitContent,
                "{arguments:?}"
            );
        }
        for arguments in [
            &["-C", "src", "status", "--short", ".mcp.json"][..],
            &["--no-pager", "-C", "src", "ls-files", ".mcp.json"],
        ] {
            assert!(access(arguments, None) == Access::Metadata, "{arguments:?}");
        }
        for arguments in [
            &["-C", "src", "diff", "--output=.shield/config.yml"][..],
            &["--no-pager", "show", "--output", ".mcp.json"],
            &["-c", "alias.show=!acme", "show"],
            &["-c", "diff.external=acme", "diff"],
            &["-Csrc", "show", "HEAD"],
            &["-cdiff.external=acme", "diff"],
            &["--config-env=core.pager=ACME_PAGER", "show"],
            &["--git-dir=elsewhere", "show"],
            &["--exec-path=elsewhere", "show"],
            &["--future-global", "show"],
            &["-C"],
            &["-c"],
        ] {
            assert!(access(arguments, None) == Access::Write, "{arguments:?}");
        }
    }

    #[test]
    fn git_global_options_resolve_directories_without_consuming_option_values_as_paths() {
        let root = assert_fs::TempDir::new().unwrap();
        let root = root.path().canonicalize().unwrap();
        let arguments = ["-C", "src", "-C", "", "-C", "..", "-c", "-C", "show"];
        let invocation = Invocation::parse(&arguments).unwrap();
        let guard = Guard {
            cache: None,
            working_files: None,
            project_reads: None,
            wildcards_expanded: false,
        };
        let reach = invocation.reach(&root, &root, OperationContext::KNOWN, guard);
        assert_eq!(reach.base, root);
        assert!(reach.known);
        assert!(!invocation.ordinary);
        let absolute = root.join("elsewhere");
        let arguments = ["-C", "src", "-C", absolute.to_str().unwrap(), "status"];
        let invocation = Invocation::parse(&arguments).unwrap();
        assert_eq!(
            invocation
                .reach(&root, &root, OperationContext::KNOWN, guard)
                .base,
            absolute
        );
    }

    #[test]
    fn git_writes_of_policy_files_from_other_content_are_blocked_or_asked() {
        let root = assert_fs::TempDir::new().unwrap();
        let root = root.path().canonicalize().unwrap();
        std::fs::create_dir_all(root.join(".shield")).unwrap();
        std::fs::write(root.join(".shield/config.yml"), "schema_version: 1\n").unwrap();
        std::fs::create_dir(root.join("src")).unwrap();
        let guard = Guard {
            cache: None,
            working_files: None,
            project_reads: None,
            wildcards_expanded: false,
        };
        let level =
            |arguments: &[&str], cwd: &Path| policy_files(arguments, &root, cwd, true, guard).0;
        for arguments in [
            &["checkout", "HEAD~3", "--", ".shield/config.yml"][..],
            &["checkout", "acme-branch", "--", "."],
            &["checkout", "HEAD~1", ".shield"],
            &["checkout", "--", ":/"],
            &["checkout", "."],
            &["checkout", "HEAD", "--", "*.yml"],
            &["restore", "--source", "HEAD~2", ".shield/rules.yml"],
            &["restore", "--source=HEAD~2", "--worktree", "--staged", "."],
            &["restore", "-s", "HEAD", "--", ".shield"],
            // A policy path cannot be reviewed without a verified worktree.
            &["restore", "--staged", ".shield/config.yml"],
            &["checkout-index", "-a", "-f"],
            &["checkout-index", "-f", "--", ".shield/config.yml"],
            &["-C", "src", "checkout", "HEAD~1", "--", ".."],
            // Without `--` a first word that is a path is written too.
            &["checkout", ".shield/config.yml", "src"],
            // Moves and removals put other content in place or drop it.
            &["mv", "acme.yml", ".shield/rules.yml"],
            &["mv", "-f", "acme.yml", ".shield/rules.yml"],
            &["rm", ".shield/rules.yml"],
        ] {
            assert!(
                level(arguments, &root) == Protection::Blocked,
                "{arguments:?}"
            );
        }
        for arguments in [
            &["apply", "acme.patch"][..],
            &["apply", "--index", "--cached", "acme.patch"],
            &["am", "acme.mbox"],
            &["stash", "pop"],
            &["stash", "apply", "stash"],
            &["read-tree", "-u", "-m", "HEAD~1"],
            &["checkout", "HEAD", "--pathspec-from-file=paths.txt"],
            &["restore", "--pathspec-from-file", "paths.txt"],
        ] {
            assert!(
                level(arguments, &root) == Protection::Undetermined,
                "{arguments:?}"
            );
        }
        // Branch switches, resets, merges and stashes are decided by a Git
        // query; writes/tests.rs covers them.
        for arguments in [
            &["checkout", "HEAD~3", "--", "src"][..],
            &["restore", "src"],
            &["apply", "--check", "acme.patch"],
            &["apply", "--cached", "acme.patch"],
            &["am", "--abort"],
            &["stash", "show", "-p"],
            &["rm", "--cached", ".shield/rules.yml"],
            &["mv", "src", "lib"],
        ] {
            assert!(level(arguments, &root) == Protection::None, "{arguments:?}");
        }
        // Agent settings files in the project are ordinary files that
        // access_paths governs; the policy files never are.
        for arguments in [
            &["checkout", "HEAD~5", "--", ".claude/settings.json"][..],
            &["restore", "--source", "HEAD~5", ".mcp.json"],
        ] {
            assert_eq!(level(arguments, &root), Protection::None, "{arguments:?}");
        }
        assert_eq!(
            level(&["checkout", "HEAD~5", "--", ".shield"], &root),
            Protection::Blocked
        );
        // From a subfolder, `.` holds no policy file.
        assert_eq!(
            level(&["checkout", "HEAD~1", "--", "."], &root.join("src")),
            Protection::None
        );
        // An unknown folder leaves every pathspec possibly covering them.
        assert_eq!(
            policy_files(
                &["checkout", "HEAD~1", "--", "src"],
                &root,
                &root,
                false,
                guard
            )
            .0,
            Protection::Blocked
        );
    }

    #[test]
    fn git_write_options_are_read_as_git_reads_them() {
        let root = assert_fs::TempDir::new().unwrap();
        let root = root.path().canonicalize().unwrap();
        std::fs::create_dir_all(root.join(".shield")).unwrap();
        std::fs::write(root.join(".shield/config.yml"), "schema_version: 1\n").unwrap();
        let guard = Guard {
            cache: None,
            working_files: None,
            project_reads: None,
            wildcards_expanded: false,
        };
        let level = |arguments: &[&str]| policy_files(arguments, &root, &root, true, guard).0;
        // Short options cluster, and long ones abbreviate.
        for (arguments, expected) in [
            (
                &["read-tree", "-mu", "HEAD~1"][..],
                Protection::Undetermined,
            ),
            (
                &["read-tree", "-um", "--reset", "HEAD~1"],
                Protection::Undetermined,
            ),
            (&["checkout-index", "--std"], Protection::Undetermined),
            (
                &["restore", "--pathspec-from=paths.txt"],
                Protection::Undetermined,
            ),
            (
                &["rm", "--pathspec-from-file=paths.txt"],
                Protection::Undetermined,
            ),
            (&["checkout-index", "-fa"], Protection::Blocked),
            (&["checkout-index", "--al"], Protection::Blocked),
            (
                &["restore", "-SW", ".shield/rules.yml"],
                Protection::Blocked,
            ),
            // `S` here is the source revision, not `--staged`.
            (
                &["restore", "-sS", ".shield/rules.yml"],
                Protection::Blocked,
            ),
            (
                &["restore", "--source", "-S", ".shield/rules.yml"],
                Protection::Blocked,
            ),
            // Options that make a command harmless match only exactly.
            (
                &["restore", "--stag", ".shield/rules.yml"],
                Protection::Blocked,
            ),
            (&["read-tree", "-m", "HEAD~1"], Protection::None),
            (&["restore", "-qS", ".shield/config.yml"], Protection::None),
            (&["checkout", "-qb", "acme-feature"], Protection::None),
            // `-b` takes `acme-feature`, so `HEAD~1` is the start point the
            // tree moves to, which Git cannot compare outside a repository.
            (
                &["checkout", "-fb", "acme-feature", "HEAD~1"],
                Protection::Undetermined,
            ),
        ] {
            assert!(level(arguments) == expected, "{arguments:?}");
        }
    }

    #[test]
    fn revision_paths_from_subfolders_keep_relocated_settings_protected() {
        let root = assert_fs::TempDir::new().unwrap();
        let root = root.path().canonicalize().unwrap();
        std::fs::create_dir(root.join("src")).unwrap();
        std::fs::create_dir(root.join("agent-home")).unwrap();
        let working_files = crate::location::WorkingFiles {
            protected: vec![root.join("agent-home")],
            ..Default::default()
        };
        let guard = Guard {
            cache: None,
            working_files: Some(&working_files),
            project_reads: None,
            wildcards_expanded: false,
        };
        for arguments in [
            vec!["-C", "src", "show", "HEAD:agent-home/settings.json"],
            vec![
                "-C",
                "src",
                "cat-file",
                "-p",
                "HEAD:agent-home/settings.json",
            ],
            vec!["-C", "src", "show", ":agent-home/settings.json"],
            vec!["-C", "src", "show", "HEAD:../agent-home/settings.json"],
        ] {
            assert!(
                content(&arguments, &root, &root, true, guard).0 == Protection::Sensitive,
                "{arguments:?}"
            );
        }
        let safe = content(
            &["-C", "src", "show", "HEAD:./agent-home/settings.json"],
            &root,
            &root,
            true,
            guard,
        );
        assert_eq!(safe.0, Protection::None);
        // An unverified reach can print the relocated folder from anywhere.
        let unknown = content(&["show", "HEAD:notes.txt"], &root, &root, false, guard);
        assert_eq!(unknown.0, Protection::Sensitive);
    }

    #[test]
    fn an_agent_home_inside_the_approved_project_follows_the_access_lists() {
        let root = assert_fs::TempDir::new().unwrap();
        let root = root.path().canonicalize().unwrap();
        std::fs::create_dir(root.join("src")).unwrap();
        let working_files = relocated_home(&root);
        let reads = ProjectReads::new(&root, &[]);
        let guard = Guard {
            cache: None,
            working_files: Some(&working_files),
            project_reads: Some(&reads),
            wildcards_expanded: false,
        };
        for (arguments, known) in [
            (
                &["-C", "src", "show", "HEAD:agent-home/settings.json"][..],
                true,
            ),
            (&["show", "HEAD:notes.txt"], false),
        ] {
            assert_eq!(
                content(arguments, &root, &root, known, guard).0,
                Protection::None,
                "{arguments:?}"
            );
        }
        // A read exclusion still keeps it out.
        let excluded = vec!["agent-home".to_owned()];
        let reads = ProjectReads::new(&root, &excluded);
        let guard = Guard {
            project_reads: Some(&reads),
            wildcards_expanded: false,
            ..guard
        };
        let shown = content(
            &["show", "HEAD:agent-home/settings.json"],
            &root,
            &root,
            true,
            guard,
        );
        assert_eq!(shown.0, Protection::DeniedRead);
    }

    /// A project that excludes `.mcp.json` from reads.
    fn excluded_settings() -> Vec<String> {
        vec![".mcp.json".to_owned()]
    }

    /// An agent configuration folder the environment relocated into `root`.
    fn relocated_home(root: &Path) -> crate::location::WorkingFiles {
        std::fs::create_dir(root.join("agent-home")).unwrap();
        std::fs::write(root.join("agent-home/settings.json"), "{}").unwrap();
        crate::location::WorkingFiles {
            protected: vec![root.join("agent-home")],
            ..Default::default()
        }
    }

    fn home_guard(working_files: &crate::location::WorkingFiles) -> Guard<'_> {
        Guard {
            cache: None,
            working_files: Some(working_files),
            project_reads: None,
            wildcards_expanded: false,
        }
    }

    #[test]
    fn history_graphs_print_no_settings_unless_they_print_patches() {
        let root = assert_fs::TempDir::new().unwrap();
        let root = root.path().canonicalize().unwrap();
        std::fs::write(root.join(".mcp.json"), "{}").unwrap();
        std::fs::create_dir(root.join("src")).unwrap();
        let excluded = excluded_settings();
        let reads = ProjectReads::new(&root, &excluded);
        let guard = read_guard(&reads);
        let level = |arguments: &[&str]| content(arguments, &root, &root, true, guard).0;
        for arguments in [
            &["log", "--oneline", "--graph", "-8", "HEAD", "origin/main"][..],
            &["log", "--graph", "--decorate", "--all", "-20"],
            &[
                "log",
                "--first-parent",
                "--no-merges",
                "--reverse",
                "--stat",
            ],
        ] {
            assert!(level(arguments) == Protection::None, "{arguments:?}");
        }
        for arguments in [
            &["log", "--graph", "-8", "-p"][..],
            &["log", "-8", "--graph", "--patch", "HEAD"],
            &["log", "--graph", "--future-option"],
            // `-o` names an output folder here, never a pathspec.
            &["format-patch", "-o", "src", "HEAD~1"],
            &["log", "-g", "-r", "-p"],
        ] {
            assert!(level(arguments) == Protection::DeniedRead, "{arguments:?}");
        }
    }

    #[test]
    fn replay_reads_no_settings_in_a_repository_that_holds_them() {
        let root = assert_fs::TempDir::new().unwrap();
        let root = root.path().canonicalize().unwrap();
        std::fs::write(root.join(".mcp.json"), "{}").unwrap();
        std::fs::create_dir(root.join(".claude")).unwrap();
        std::fs::write(root.join(".claude/settings.json"), "{}").unwrap();
        std::fs::create_dir(root.join("src")).unwrap();
        let excluded = excluded_settings();
        let reads = ProjectReads::new(&root, &excluded);
        let guard = read_guard(&reads);
        let level = |arguments: &[&str]| footprint(arguments, &root, &root, true, guard).0;
        for arguments in [
            &["replay", "--onto", "main", "A..B"][..],
            &["-C", "src", "replay", "--onto", "origin/main", "A..B"],
            &["replay", "--contained", "--onto", "main", "A..B"],
            &["replay", "--advance", "main", "A..B"],
        ] {
            assert!(level(arguments) == Protection::None, "{arguments:?}");
        }
        // Printing an excluded blob stays closed, and so does replay with a
        // caller-supplied merge driver, which is code that can read anything.
        for arguments in [
            &["show", "HEAD:.mcp.json"][..],
            &[
                "-c",
                "merge.acme.driver=true",
                "replay",
                "--onto",
                "main",
                "A..B",
            ],
            &[
                "--config-env=merge.Acme.Driver=ACME",
                "replay",
                "--advance",
                "main",
                "A..B",
            ],
        ] {
            assert!(level(arguments) == Protection::DeniedRead, "{arguments:?}");
        }
    }

    #[test]
    fn show_narrows_commit_ids_but_not_other_objects() {
        let root = assert_fs::TempDir::new().unwrap();
        let root = root.path().canonicalize().unwrap();
        let home = relocated_home(&root);
        std::fs::write(root.join("CHANGELOG.md"), "# Acme\n").unwrap();
        let git = |args: &[&str]| {
            let output = crate::test_support::git()
                .current_dir(&root)
                .args(["-c", "user.name=Acme", "-c", "user.email=acme@example.com"])
                .args(args)
                .output()
                .unwrap();
            assert!(output.status.success(), "{args:?}");
            String::from_utf8(output.stdout).unwrap().trim().to_owned()
        };
        git(&["init", "-q"]);
        git(&["add", "."]);
        git(&["commit", "-q", "-m", "Acme"]);
        let commit = git(&["rev-parse", "HEAD"]);
        let short = &commit[..8];
        let blob = git(&["rev-parse", "HEAD:agent-home/settings.json"]);
        let tree = format!("{short}^{{tree}}");
        let guard = home_guard(&home);
        let level = |arguments: &[&str]| content(arguments, &root, &root, true, guard).0;
        git(&["update-ref", "refs/remotes/origin/present", "HEAD"]);
        for name in ["refs/remotes/origin/present", "refs/remotes/origin/absent"] {
            assert_eq!(level(&["show-ref", "--verify", name]), Protection::None);
        }
        for arguments in [
            &["show", "--stat", short, "--", "CHANGELOG.md"][..],
            &["show", short, "--", "CHANGELOG.md"],
            &["show", "--stat", &commit],
            &["show", "--name-only", &format!("{short}^0")],
        ] {
            assert!(level(arguments) == Protection::None, "{arguments:?}");
        }
        for arguments in [
            // A pathspec never narrows a blob or tree.
            &["show", &blob, "--", "CHANGELOG.md"][..],
            &["show", "--stat", &blob],
            &["show", &tree, "--", "CHANGELOG.md"],
            &["show", "--stat", "deadbeef", "--", "CHANGELOG.md"],
            &["show", short, &blob, "--", "CHANGELOG.md"],
            // Commit patches still check what they print.
            &["show", short],
            &["show", short, "--", "agent-home/settings.json"],
        ] {
            assert!(level(arguments) == Protection::Sensitive, "{arguments:?}");
        }
    }

    #[test]
    fn common_listings_and_summaries_print_no_settings() {
        let root = assert_fs::TempDir::new().unwrap();
        let root = root.path().canonicalize().unwrap();
        let home = relocated_home(&root);
        std::fs::create_dir(root.join("src")).unwrap();
        let guard = home_guard(&home);
        let failing: Vec<&str> = COMMON_LISTINGS
            .iter()
            .copied()
            .filter(|command| {
                let arguments: Vec<&str> = command.split(' ').collect();
                content(&arguments, &root, &root, true, guard).0 != Protection::None
            })
            .collect();
        assert!(failing.is_empty(), "{failing:#?}");
    }

    /// Everyday listings and summaries, each word separated by one space.
    const COMMON_LISTINGS: &[&str] = &[
        "log --oneline -n 20",
        "log --pretty=format:%h -10",
        "log --format=%H -1 --no-color",
        "log --abbrev-commit --oneline main..HEAD",
        "log --stat -5",
        "log --name-status HEAD~3..HEAD",
        "log --author=Acme --since=2.weeks --date=short",
        "log --grep=fix -i --invert-grep --oneline",
        "log --regexp-ignore-case --extended-regexp --grep x",
        "log -g --oneline",
        "log --walk-reflogs --oneline",
        "log --oneline --no-walk --do-walk HEAD",
        "log --left-right --cherry --oneline main...HEAD",
        "log --ancestry-path --full-history --simplify-by-decoration",
        "log --show-signature --no-notes --use-mailmap -1",
        "log --oneline --follow -- src",
        "log -S needle --oneline --pickaxe-regex",
        "log --count --oneline",
        "show --stat HEAD",
        "show -s --format=%B HEAD",
        "show --abbrev-commit --no-patch --oneline HEAD",
        "show --name-only --pretty= HEAD",
        "diff --stat --merge-base main",
        "diff --name-only -w HEAD~1",
        "diff --cached --numstat --find-renames",
        "diff --dirstat=files --shortstat",
        "diff -R --stat --submodule=log --ignore-submodules",
        "diff-tree --no-commit-id --name-only -r HEAD",
        "diff-tree -r --name-status --root HEAD",
        "status -sb",
        "status --short --branch --untracked-files=all",
        "status -s -uno --ignore-submodules=dirty --renames",
        "status --porcelain=v1 -z --find-renames=50",
        "status --porcelain=v2 --untracked-files=all",
        "ls-files -o --exclude-standard",
        "ls-files --others --directory --no-empty-directory",
        "ls-files -m -d -c -t -z",
        "ls-files --recurse-submodules --sparse",
        "reflog -n 10 --date=iso",
        "reflog show --oneline -20",
        "stash list --oneline --date=relative",
        "-C src grep --line-number needle",
        "-C src grep -n -i -w -I needle",
        "-C src grep --count --files-with-matches needle",
        "-C src grep -l -E -F -P needle",
        "-C src grep --ignore-case --word-regexp --untracked x",
        "-C src grep -o -h -H --only-matching needle",
        "-C src grep --fixed-strings --perl-regexp --recurse-submodules x",
    ];

    #[test]
    fn revision_paths_name_blobs_but_not_message_searches() {
        for (word, path) in [
            ("HEAD:.mcp.json", Some(".mcp.json")),
            (":.mcp.json", Some(".mcp.json")),
            (":0:.mcp.json", Some(".mcp.json")),
            (
                "main@{2026-01-01 10:00:00}:.codex/hooks.json",
                Some(".codex/hooks.json"),
            ),
            ("HEAD:", Some("")),
            (":/fix settings", None),
            ("HEAD~1", None),
        ] {
            assert_eq!(revision_path(word), path, "{word}");
        }
    }

    #[test]
    fn option_values_never_narrow_a_patch_to_a_pathspec() {
        let root = assert_fs::TempDir::new().unwrap();
        std::fs::create_dir(root.path().join("src")).unwrap();
        let specs = |words: &[&'static str]| pathspecs(words, root.path(), false, false);
        assert_eq!(specs(&["-p", "src"]), ["src"]);
        assert_eq!(specs(&["-p", "--author", "src"]), [] as [&str; 0]);
        assert_eq!(specs(&["-p", "-n", "src"]), [] as [&str; 0]);
        assert_eq!(specs(&["--ignore-matching-lines", "src"]), [] as [&str; 0]);
        assert_eq!(specs(&["--diff-merges", "src"]), [] as [&str; 0]);
        assert_eq!(specs(&["--future-option", "src"]), [] as [&str; 0]);
        assert_eq!(specs(&["--future-option", "--", "src"]), [] as [&str; 0]);
        assert_eq!(specs(&["src", "--future-option"]), [] as [&str; 0]);
        assert_eq!(specs(&["--ignore-matching-lines=src", "src"]), ["src"]);
        assert_eq!(specs(&["--ignore-matching-lines", "--", "src"]), ["src"]);
        assert_eq!(specs(&["-wI", "src", "src"]), ["src"]);
        assert_eq!(
            specs(&["-p", "--", "missing", ".mcp.json"]),
            ["missing", ".mcp.json"]
        );
        // The first word of a grep is its pattern, even when it names a folder.
        assert_eq!(
            pathspecs(&["src"], root.path(), true, false),
            [] as [&str; 0]
        );
        assert_eq!(
            pathspecs(&["-e", "src", "src"], root.path(), true, false),
            ["src"]
        );
    }

    #[test]
    fn patch_options_include_clusters_but_not_attached_values() {
        assert!(patch(&["-p"]));
        assert!(patch(&["-wp"]));
        assert!(patch(&["-U3"]));
        assert!(patch(&["--word-diff=color"]));
        assert!(!patch(&["--stat"]));
        assert!(!patch(&["-Supdate"]));
        assert!(!patch(&["--", "-p"]));
        assert!(!patch(&["--author", "--patch"]));
        assert!(!summary(&["--ignore-matching-lines", "--stat"]));
    }

    #[test]
    fn prior_mutation_skips_git_read_narrowing_without_false_positives() {
        let fixture = assert_fs::TempDir::new().unwrap();
        let root = fixture.path().canonicalize().unwrap();
        std::fs::create_dir(root.join("src")).unwrap();
        std::fs::write(root.join("src/app.txt"), "acme\n").unwrap();
        std::fs::create_dir(root.join("agent-home")).unwrap();
        std::fs::write(root.join("agent-home/settings.json"), "{}\n").unwrap();
        let run_git = |args: &[&str]| {
            let output = crate::test_support::git()
                .current_dir(&root)
                .args([
                    "-c",
                    "user.name=Acme",
                    "-c",
                    "user.email=acme@example.com",
                    "-c",
                    "init.defaultBranch=main",
                    "-c",
                    "commit.gpgsign=false",
                ])
                .args(args)
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{args:?}: {}",
                String::from_utf8_lossy(&output.stderr)
            );
            String::from_utf8(output.stdout).unwrap().trim().to_owned()
        };
        run_git(&["init", "-q"]);
        run_git(&["add", "--", "src", "agent-home"]);
        run_git(&["commit", "-q", "-m", "Acme base"]);
        let head = run_git(&["rev-parse", "HEAD"]);
        let mutated = OperationContext {
            cwd_known: true,
            filesystem_known: false,
        };
        let plain = Guard {
            cache: None,
            working_files: None,
            project_reads: None,
            wildcards_expanded: false,
        };
        let working = crate::location::WorkingFiles {
            protected: vec![root.join("agent-home")],
            ..Default::default()
        };
        let relocated = Guard {
            working_files: Some(&working),
            ..plain
        };
        let check =
            |args: &[&str], context, guard| inspected(args, &root, &root, context, guard).finding.0;
        let show = ["show", head.as_str(), "--", "src/app.txt"];
        // Without denied reads or a relocated agent home, skipping live
        // commit/path narrowing after a prior mutation stays allow-neutral.
        assert_eq!(check(&show, mutated, plain), Protection::None);
        assert_eq!(
            check(&["log", "-p", "src"], mutated, plain),
            Protection::None
        );
        // With a relocated agent home inside the repository, prior mutation
        // skips pre-execution commit and disk-existence narrowing, while an
        // explicit `--` pathspec still narrows cleanly.
        assert_eq!(
            check(&show, OperationContext::KNOWN, relocated),
            Protection::None
        );
        assert_eq!(check(&show, mutated, relocated), Protection::Sensitive);
        assert_eq!(
            check(&["log", "-p", "src"], OperationContext::KNOWN, relocated),
            Protection::None
        );
        assert_eq!(
            check(&["log", "-p", "src"], mutated, relocated),
            Protection::Sensitive
        );
        assert_eq!(
            check(&["log", "-p", "--", "src"], mutated, relocated),
            Protection::None
        );
    }
}
