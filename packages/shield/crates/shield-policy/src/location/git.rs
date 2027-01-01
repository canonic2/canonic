//! Output paths for Git's diff and revision commands. Unverified argument
//! boundaries and possible direct file reads cannot establish write coverage.
use super::{Descendants, Target, Targets, join_operand};
use std::{
    fs,
    io::ErrorKind,
    path::{Component, Path},
};

/// A `-c` editor setting with no effect of its own, the usual way to skip the
/// commit or todo editor. `:` makes Git skip the editor and `true` runs the
/// `true` found on `PATH`, the same lookup the configured editor uses; neither
/// changes what Git reads. It is not a guarantee that no editor runs:
/// `GIT_EDITOR` takes precedence, and `sequence.editor` covers only the todo
/// list, so the command remains equivalent to the one without the setting.
#[must_use]
pub fn noop_editor(config: &str) -> bool {
    let Some((key, value)) = config.split_once('=') else {
        return false;
    };
    ["core.editor", "sequence.editor"].contains(&key.to_ascii_lowercase().as_str())
        && ["true", ":"].contains(&value)
}

/// Whether Git only reports on the repository. `status` may refresh the index,
/// which neither adds nor renames a file that a later command reads. Output
/// files and external diff programs are excluded, also as abbreviated options.
pub(super) fn inspects_only(arguments: &[String]) -> bool {
    if crate::effects::is_verified_fast_export_args(arguments) {
        return true;
    }
    let mut rest = arguments.iter().map(String::as_str);
    let command = loop {
        match rest.next() {
            Some("-C" | "--git-dir" | "--work-tree") => {
                rest.next();
            }
            Some("-P" | "--no-pager" | "--no-optional-locks") => {}
            Some(word) if word.starts_with("--git-dir=") || word.starts_with("--work-tree=") => {}
            command => break command,
        }
    };
    if command == Some("branch") {
        return lists_branches(rest);
    }
    let is_grep = command == Some("grep");
    let writes = |word: &str| {
        word.starts_with("--ou")
            || word.starts_with("--ext")
            || is_grep
                && (word.starts_with("--op")
                    || (word.starts_with('-') && !word.starts_with("--") && word.contains('O')))
    };
    matches!(
        command,
        Some(
            "status"
                | "log"
                | "show"
                | "diff"
                | "grep"
                | "blame"
                | "describe"
                | "rev-parse"
                | "rev-list"
                | "merge-base"
                | "ls-files"
                | "ls-tree"
        )
    ) && !rest
        .take_while(|word| !(is_grep && *word == "--"))
        .any(writes)
}

/// Whether `git branch` only lists. It creates a branch for a name given
/// without an option that selects the list mode.
fn lists_branches<'a>(mut words: impl Iterator<Item = &'a str>) -> bool {
    let mut lists = false;
    let mut names = false;
    while let Some(word) = words.next() {
        match word.split_once('=').map_or(word, |(name, _)| name) {
            "--list" | "--show-current" | "--contains" | "--no-contains" | "--merged"
            | "--no-merged" | "--points-at" => lists = true,
            "--sort" | "--format" => {
                if !word.contains('=') {
                    words.next();
                }
            }
            "--all" | "--remotes" | "--verbose" | "--ignore-case" | "--column" | "--no-column"
            | "--color" | "--no-color" | "--abbrev" | "--no-abbrev" => {}
            _ if !word.starts_with('-') => names = true,
            _ => {
                if !word[1..].bytes().all(|flag| b"alriv".contains(&flag)) {
                    return false;
                }
                lists |= word.contains('l');
            }
        }
    }
    lists || !names
}

/// Git opens each named file during option parsing. Resolve relative output
/// against the invocation directory after any policy-normalized -C.
pub(super) fn output(arguments: &[String], cwd: &Path, stable: bool) -> Targets {
    let arguments = match arguments {
        [option, rest @ ..] if matches!(option.as_str(), "--no-pager" | "-P") => rest,
        _ => arguments,
    };
    let arguments = match arguments {
        [option, setting, rest @ ..] if option == "-c" && noop_editor(setting) => rest,
        _ => arguments,
    };
    let Some((command, words)) = arguments.split_first() else {
        return Targets::default();
    };
    if let Some(targets) = working_tree_mutation(command, words, cwd) {
        return targets;
    }
    if !stable
        || !matches!(
            command.as_str(),
            "diff" | "show" | "log" | "diff-tree" | "diff-index" | "whatchanged"
        )
    {
        return Targets::default();
    }
    let diff = command == "diff";
    // Git looks for --no-index before parsing the diff options and their values.
    if diff && words.iter().any(|word| word == "--no-index") {
        return Targets::default();
    }
    let mut targets = Targets {
        complete: true,
        ..Targets::default()
    };
    let mut operands = Vec::new();
    let mut separated = false;
    let mut words = words.iter().map(String::as_str);
    while let Some(word) = words.next() {
        let (name, attached) = word
            .split_once('=')
            .map_or((word, None), |(name, value)| (name, Some(value)));
        if separated || !word.starts_with('-') || word == "-" {
            if separated && name == "--output" {
                targets.complete = false;
            }
            if diff && operands.len() < 2 {
                operands.push(word);
            }
            continue;
        }
        if word == "--" {
            separated = true;
            continue;
        }
        match arity(command, name) {
            Some(Arity::Value) => {
                let value = attached.or_else(|| words.next());
                // Some parsers look for the separator before parsing options,
                // so a standalone -- is never proof of an option's value.
                let Some(value) = value.filter(|value| *value != "--") else {
                    targets.complete = false;
                    break;
                };
                if name == "--output" {
                    if value.is_empty() {
                        targets.complete = false;
                        break;
                    }
                    targets.items.push(Target {
                        action: "write",
                        role: "destination",
                        path: join_operand(cwd, value, &mut targets.complete),
                        recursive: false,
                        descendants: Descendants::All,
                        follow: true,
                    });
                }
            }
            Some(Arity::OptionalAttached) => {}
            Some(Arity::Attached) if attached.is_some() => {}
            Some(Arity::Flag) if attached.is_none() => {}
            _ => {
                targets.complete = false;
                break;
            }
        }
    }
    // No-index can be implicit even with a valid output option, and two
    // operands can then name files outside the repository. Git checks that
    // both paths exist before reading either, so one operand that names no
    // file rules the comparison out, as with a revision and a pathspec. Git
    // opens each output first, so an output that can create that operand
    // proves nothing.
    if targets.complete && !targets.items.is_empty() && operands.len() == 2 {
        targets.complete = operands.iter().any(|word| {
            missing_file(cwd, word)
                && !targets
                    .items
                    .iter()
                    .any(|output| may_create(&output.path, word))
        });
    }
    targets
}

/// Whether opening `output` can create the missing operand `word`. Opening
/// creates the output's own name, or any name through a dangling link.
fn may_create(output: &Path, word: &str) -> bool {
    if fs::metadata(output).is_ok() {
        return false;
    }
    let (Some(created), Some(operand)) = (
        output.file_name().and_then(|name| name.to_str()),
        Path::new(word).file_name().and_then(|name| name.to_str()),
    ) else {
        return true;
    };
    // Case-insensitive volumes fold more than ASCII. Windows also strips
    // trailing dots and can give a long name an 8.3 short name.
    let fold = |name: &str| {
        let name = if cfg!(windows) {
            name.trim_end_matches('.')
        } else {
            name
        };
        name.to_ascii_lowercase()
    };
    output.is_symlink()
        || !created.is_ascii()
        || fold(created) == fold(operand)
        || (cfg!(windows) && short_name(created, operand))
}

/// Whether `operand` can be the 8.3 short name Windows gives `created`, such
/// as `REVIEW~1.DIF` for `review-notes.diff`. The short name starts with up to
/// six characters of the long name, without spaces and dots and with
/// characters 8.3 names forbid replaced by `_`.
fn short_name(created: &str, operand: &str) -> bool {
    let Some((prefix, _)) = operand.split_once('~') else {
        return false;
    };
    let long: String = created
        .chars()
        .filter(|c| !matches!(c, ' ' | '.'))
        .map(|c| {
            if "+,;=[]".contains(c) {
                '_'
            } else {
                c.to_ascii_lowercase()
            }
        })
        .collect();
    (1..=6).contains(&prefix.len()) && long.starts_with(&prefix.to_ascii_lowercase())
}

fn working_tree_mutation(command: &str, words: &[String], cwd: &Path) -> Option<Targets> {
    let split = words.iter().position(|word| word == "--");
    if command == "reset"
        && split.is_none()
        && words
            .iter()
            .any(|word| matches!(word.as_str(), "--hard" | "--merge" | "--keep"))
        && words.iter().all(|word| {
            !word.starts_with('-')
                || matches!(
                    word.as_str(),
                    "--hard" | "--merge" | "--keep" | "--quiet" | "-q"
                )
        })
    {
        let root = cwd
            .ancestors()
            .find(|path| path.join(".git").symlink_metadata().is_ok())?;
        return Some(Targets {
            items: vec![working_tree_target(root.to_path_buf())],
            // A worktree-changing reset also depends on repository state.
            ..Targets::default()
        });
    }
    if command != "restore" {
        return None;
    }
    let args = words.iter().map(String::as_str).collect::<Vec<_>>();
    let items = restore_operands(&args)?
        .into_iter()
        .filter(|word| !word.starts_with(':') && !word.contains(['*', '?', '[']))
        .map(|word| working_tree_target(cwd.join(word)))
        .collect();
    Some(Targets {
        items,
        ..Targets::default()
    })
}

/// Literal operand forms shared with the native path guard. `None` leaves
/// unresolved selectors and modes to the caller's conservative fallback.
#[must_use]
pub fn restore_operands<'a>(arguments: &[&'a str]) -> Option<Vec<&'a str>> {
    let mut words = arguments.iter().copied();
    let mut paths = Vec::new();
    let mut staged = false;
    let mut worktree = false;
    while let Some(word) = words.next() {
        match word {
            "--" => {
                paths.extend(words);
                break;
            }
            "-S" | "--staged" => staged = true,
            "-W" | "--worktree" => worktree = true,
            "-q" | "--quiet" | "--overlay" | "--no-overlay" | "--ignore-unmerged" | "--ours"
            | "--theirs" => {}
            "-s" | "--source" | "--conflict" => {
                words
                    .next()
                    .filter(|value| !value.is_empty() && *value != "--")?;
            }
            _ if word
                .strip_prefix("--source=")
                .or_else(|| word.strip_prefix("--conflict="))
                .or_else(|| word.strip_prefix("-s"))
                .is_some_and(|value| !value.is_empty()) => {}
            _ if !word.starts_with('-') || word == "-" => paths.push(word),
            _ => return None,
        }
    }
    if staged && !worktree {
        paths.clear();
    }
    Some(paths)
}

fn working_tree_target(path: std::path::PathBuf) -> Target {
    Target {
        action: "write",
        role: "git worktree path",
        path,
        recursive: true,
        descendants: Descendants::All,
        follow: false,
    }
}

enum Arity {
    Flag,
    Value,
    Attached,
    OptionalAttached,
}

// Exact spellings with verified arity. Git's native protected-path scan also
// recognizes forms whose arity is approximate, which cannot prove coverage here.
fn arity(command: &str, name: &str) -> Option<Arity> {
    Some(match name {
        "--decorate-refs" | "--decorate-refs-exclude"
            if matches!(command, "log" | "show" | "whatchanged") =>
        {
            Arity::Value
        }
        "--output"
        | "--line-prefix"
        | "--src-prefix"
        | "--dst-prefix"
        | "--output-indicator-new"
        | "--output-indicator-old"
        | "--output-indicator-context"
        | "--word-diff-regex"
        | "--diff-algorithm"
        | "--diff-filter"
        | "--inter-hunk-context"
        | "--ignore-matching-lines"
        | "--author"
        | "--committer"
        | "--grep"
        | "--encoding"
        | "--date"
        | "--since"
        | "--since-as-filter"
        | "--until"
        | "--max-count"
        | "--skip"
        | "-n"
        | "-S"
        | "-G"
        | "-I" => Arity::Value,
        "--format" => Arity::Attached,
        "--stat" | "--dirstat" | "--dirstat-by-file" | "--color" | "--color-words"
        | "--word-diff" | "--abbrev" | "--relative" | "--pretty" | "--decorate" | "--unified"
        | "-U" | "-M" | "-C" | "-B" => Arity::OptionalAttached,
        "--cached"
        | "--staged"
        | "--patch"
        | "--no-patch"
        | "--raw"
        | "--patch-with-raw"
        | "--patch-with-stat"
        | "--name-only"
        | "--name-status"
        | "--numstat"
        | "--shortstat"
        | "--summary"
        | "--check"
        | "--binary"
        | "--full-index"
        | "--exit-code"
        | "--quiet"
        | "--text"
        | "--ignore-all-space"
        | "--ignore-space-change"
        | "--ignore-space-at-eol"
        | "--ignore-blank-lines"
        | "--no-color"
        | "--no-ext-diff"
        | "--no-textconv"
        | "--oneline"
        | "--graph"
        | "--no-decorate"
        | "--no-abbrev-commit"
        | "--abbrev-commit"
        | "--all"
        | "--first-parent"
        | "--reverse"
        | "--no-renames"
        | "--i-still-use-this"
        | "-p"
        | "-s"
        | "-u"
        | "-w"
        | "-b"
        | "-a"
        | "-R" => Arity::Flag,
        _ if name.starts_with('-')
            && name.len() > 1
            && name[1..].bytes().all(|byte| byte.is_ascii_digit()) =>
        {
            Arity::Flag
        }
        _ if name.starts_with('-')
            && name.len() > 2
            && b"nSGIUCBM".contains(&name.as_bytes()[1]) =>
        {
            Arity::OptionalAttached
        }
        _ => return None,
    })
}

fn missing_file(cwd: &Path, word: &str) -> bool {
    let path = Path::new(word);
    word != "-"
        && !word.is_empty()
        && word
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b".-_/~^@{}".contains(&byte))
        && path.components().all(ordinary_component)
        && fs::symlink_metadata(cwd.join(path))
            .is_err_and(|error| error.kind() == ErrorKind::NotFound)
}

fn ordinary_component(part: Component<'_>) -> bool {
    let Component::Normal(name) = part else {
        return false;
    };
    if cfg!(windows) {
        // Metadata absence does not prove that a DOS device name cannot open.
        let Some(name) = name.to_str() else {
            return false;
        };
        let stem = name.split('.').next().unwrap_or(name).to_ascii_uppercase();
        return !matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
            && !(stem.len() == 4
                && (stem.starts_with("COM") || stem.starts_with("LPT"))
                && stem.as_bytes()[3].is_ascii_digit());
    }
    true
}

#[cfg(test)]
mod tests {
    use super::{inspects_only, short_name, working_tree_mutation};

    #[test]
    fn git_grep_inspects_only_unless_it_opens_files_in_a_pager() {
        let words = |args: &[&str]| args.iter().map(|arg| (*arg).to_owned()).collect::<Vec<_>>();
        for allowed in [
            &["grep", "-n", "test", "--", "README.md"][..],
            &["-C", "sub", "grep", "-n", "test", "--", "-O"],
            &["--no-pager", "grep", "-F", "needle"],
        ] {
            assert!(inspects_only(&words(allowed)), "{allowed:?}");
        }
        for rejected in [
            &["grep", "-O", "vim", "test"][..],
            &["grep", "-nO", "test"],
            &["grep", "--open-files-in-pager=vim", "test"],
            &["grep", "--open-files-in-pager", "vim", "test"],
        ] {
            assert!(!inspects_only(&words(rejected)), "{rejected:?}");
        }
    }

    #[test]
    fn git_inspects_only_through_repository_options_and_branch_listings() {
        let words = |args: &[&str]| args.iter().map(|arg| (*arg).to_owned()).collect::<Vec<_>>();
        for allowed in [
            &["--git-dir", "acme/.git", "log", "-1"][..],
            &["--git-dir=acme/.git", "--work-tree=acme", "status"],
            &["--work-tree", "acme", "--no-pager", "diff"],
            &["branch"],
            &["branch", "-avv"],
            &["branch", "--show-current"],
            &["branch", "--list", "acme/*"],
            &["branch", "-rl", "acme/*"],
            &["branch", "--contains", "HEAD", "--sort", "-committerdate"],
            &["branch", "--format=%(refname)", "--merged", "main"],
        ] {
            assert!(inspects_only(&words(allowed)), "{allowed:?}");
        }
        for rejected in [
            &["--git-dir", "acme/.git", "fetch"][..],
            &["--git-dir=acme/.git", "diff", "--output=out.diff"],
            &["--git-dir", "log", "fetch"],
            &["-c", "diff.external=./acme", "diff"],
            &["branch", "acme"],
            &["branch", "-v", "acme"],
            &["branch", "--sort", "refname", "acme"],
            &["branch", "-d", "acme"],
            &["branch", "-m", "acme", "other"],
            &["branch", "--list", "--delete", "acme"],
            &["branch", "--set-upstream-to=origin/main"],
        ] {
            assert!(!inspects_only(&words(rejected)), "{rejected:?}");
        }
    }

    #[test]
    fn short_names_match_the_long_names_they_abbreviate_only() {
        assert!(short_name("review-notes.diff", "REVIEW~1.DIF"));
        assert!(short_name("a b.c.diff", "abc~1"));
        assert!(short_name("acme+x.diff", "ACME_X~2.DIF"));
        assert!(short_name("head-review.diff", "HEAD~1"));
        for (created, operand) in [
            ("review.diff", "HEAD~1"),
            ("review.diff", "HEAD~1...HEAD"),
            ("review.diff", "~1"),
            ("review-notes.diff", "REVIEWN~1"),
            ("review.diff", "review.diff"),
        ] {
            assert!(!short_name(created, operand), "{created} {operand}");
        }
    }

    #[test]
    fn only_supported_worktree_resets_and_restores_name_write_targets() {
        let root = assert_fs::TempDir::new().unwrap();
        std::fs::create_dir(root.join(".git")).unwrap();
        let cwd = root.join("src");
        std::fs::create_dir(&cwd).unwrap();
        let paths = |words: &[&str]| {
            let (command, words) = words.split_first().unwrap();
            let words: Vec<String> = words.iter().map(|word| (*word).to_owned()).collect();
            working_tree_mutation(command, &words, &cwd).map(|targets| {
                targets
                    .items
                    .into_iter()
                    .map(|target| target.path)
                    .collect::<Vec<_>>()
            })
        };
        let whole = Some(vec![root.to_path_buf()]);
        assert_eq!(paths(&["reset", "--hard", "HEAD~1"]), whole);
        assert_eq!(paths(&["reset", "-q", "--keep"]), whole);
        for restore in [
            &["restore", "a.txt"][..],
            &[
                "restore",
                "--worktree",
                "--source=HEAD",
                "--",
                "a.txt",
                ":/b",
            ],
            &["restore", "--source", "HEAD", "--", "a.txt"],
            &["restore", "-s", "HEAD", "a.txt"],
            &["restore", "-sHEAD", "a.txt"],
            &["restore", "-S", "--worktree", "--", "a.txt"],
        ] {
            assert_eq!(paths(restore), Some(vec![cwd.join("a.txt")]), "{restore:?}");
        }
        assert_eq!(
            paths(&["restore", "--", "status:latest.txt", ":/a.txt", "*.txt"]),
            Some(vec![cwd.join("status:latest.txt")])
        );
        assert_eq!(paths(&["restore", "--staged", "--", "a.txt"]), Some(vec![]));
        for unmodeled in [
            &["reset", "--soft", "HEAD"][..],
            &["reset", "--hard", "--", "a.txt"],
            &["reset", "--hard", "--recurse-submodules"],
            &["restore", "--patch", "--", "a.txt"],
            &["restore", "--source", "--", "a.txt"],
            &["checkout", "--", "a.txt"],
        ] {
            assert_eq!(paths(unmodeled), None, "{unmodeled:?}");
        }
    }
}
