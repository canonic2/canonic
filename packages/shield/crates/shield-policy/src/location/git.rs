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
    // No-index can be implicit even with a valid output option. Two operands
    // can require file reads, including outside the repository. Keep the
    // revision-only case when neither can name existing input. Opening a new
    // output can only create an empty file before Git reads the inputs.
    if targets.complete && !targets.items.is_empty() && operands.len() == 2 {
        targets.complete = operands.iter().all(|word| missing_file(cwd, word));
    }
    targets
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
    use super::working_tree_mutation;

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
