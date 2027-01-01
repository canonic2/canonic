//! Effects of supported Gate CLI inspection and discard forms.

use super::{Descendants, Target, Targets};
use crate::policy::resolution::normalized::Input;
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Effect {
    Metadata,
    Read,
    Discard,
}

#[must_use]
pub fn matches_executable(executable: &str) -> bool {
    super::installed_tool(executable, "gate", ".local/bin/gate")
}

/// Gate resolves pathspecs from the checkout discovered above the physical cwd.
/// Discard selects initialized storage even when a nested policy is unaccepted.
#[must_use]
pub fn project_worktree(project: &Path, cwd: &Path, command: &str) -> Option<PathBuf> {
    const STATE: &str = ".gate/state/worktree.json";
    let project = project.canonicalize().ok()?;
    let cwd = cwd.canonicalize().ok()?;
    if !cwd.starts_with(&project) {
        return None;
    }
    let accepted = command == "discard";
    let mut policy_root = None;
    for folder in cwd.ancestors() {
        match folder.join(STATE).metadata() {
            Ok(metadata) if accepted || metadata.is_file() => {
                return (folder == project).then_some(project);
            }
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => return None,
        }
        // A grouped gate.yml belongs to the parent of .config.
        if policy_root.is_none() && folder.starts_with(&project) {
            let grouped = folder.file_name().is_some_and(|name| name == ".config");
            for file in if grouped {
                &[".config/gate.yml"][..]
            } else {
                &["gate.yml", ".config/gate.yml"][..]
            } {
                match folder.join(file).symlink_metadata() {
                    Ok(_) if accepted => {
                        policy_root = Some(folder);
                        break;
                    }
                    Ok(_) => return (folder == project).then_some(project),
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                    Err(_) => return None,
                }
            }
        }
        if let Some(container) = folder.parent()
            && container
                .file_name()
                .is_some_and(|name| name == "worktrees")
            && let Some(gate) = container.parent()
            && gate.file_name().is_some_and(|name| name == ".gate")
            && gate.join("state/worktree.json").exists()
        {
            return None;
        }
        if !accepted && folder == project {
            break;
        }
    }
    // In an uninitialized checkout, retain proposed path evidence for previews.
    // Any initialized ancestor would have decided the actual discard root above.
    (policy_root == Some(project.as_path())).then_some(project)
}

#[must_use]
pub fn inspect<'a>(arguments: &[&'a str]) -> Option<(Effect, &'a str, Vec<&'a str>)> {
    let arguments = arguments.strip_prefix(&["--json"]).unwrap_or(arguments);
    let (&command, options) = arguments.split_first()?;
    let split = options.iter().position(|arg| *arg == "--");
    let (options, literal) = split.map_or((options, &[][..]), |at| {
        (&options[..at], &options[at + 1..])
    });
    let mut words = options.iter().copied();
    let mut operands = Vec::new();
    let mut dry_run = false;
    while let Some(arg) = words.next() {
        match arg.split('=').next()? {
            "--project" | "--config" => return None,
            "--dry-run" if command == "discard" && arg == "--dry-run" => dry_run = true,
            "-r"
            | "--repo"
            | "--confirm"
            | "--resume"
            | "--stat-width"
            | "--stat-name-width"
            | "--stat-graph-width"
            | "--stat-count"
            | "-U"
            | "--unified"
            | "--inter-hunk-context"
            | "--diff-filter"
                if !arg.contains('=') =>
            {
                if words.next().is_none_or(|value| value.starts_with('-')) {
                    return None;
                }
            }
            _ if !arg.starts_with('-') => operands.push(arg),
            _ => {}
        }
    }
    let effect = match command {
        "explain" | "status" => Effect::Metadata,
        "diff" => Effect::Read,
        "discard" if dry_run => Effect::Read,
        "discard" => Effect::Discard,
        _ => return None,
    };
    if command == "diff" && split.is_some() {
        operands.clear();
    }
    operands.extend_from_slice(literal);
    Some((effect, command, operands))
}

/// Whether a Gate CLI invocation only reads or inspects repository state
/// without changing files.
pub(super) fn inspects_only(arguments: &[String]) -> bool {
    let words: Vec<_> = arguments.iter().map(String::as_str).collect();
    if matches!(
        words.strip_prefix(&["--json"]).unwrap_or(&words),
        ["worktree", "list" | "status", ..]
            | ["branch", "list", ..]
            | ["remote", "list" | "show" | "get-url", ..]
            | ["doctor", ..]
    ) {
        return true;
    }
    let Some((Effect::Metadata | Effect::Read, _, _)) = inspect(&words) else {
        return false;
    };
    !words
        .iter()
        .take_while(|word| **word != "--")
        .any(|word| word.starts_with("--ou") || word.starts_with("--ext"))
}

pub(super) fn targets(input: &Input, project: &Path, cwd: &Path) -> Option<Targets> {
    let Input::Argv {
        executable,
        arguments,
        ..
    } = input
    else {
        return None;
    };
    if !matches_executable(executable) {
        return None;
    }
    let words: Vec<_> = arguments.iter().map(String::as_str).collect();
    let (effect, command, mut paths) = inspect(&words)?;
    let worktree = project_worktree(project, cwd, command)?;
    // Without a separator Gate treats leading operands as possible revisions.
    // A live file disambiguates the first operand: a matching revision then
    // causes Gate to refuse. Unresolved forms may inspect the entire checkout.
    if paths.is_empty()
        || command == "diff"
            && !words.contains(&"--")
            && paths
                .first()
                .is_none_or(|path| worktree.join(path).symlink_metadata().is_err())
    {
        paths = vec!["."];
    }
    let actions: &[_] = match effect {
        Effect::Metadata => &["metadata"],
        Effect::Read => &["read"],
        Effect::Discard => &["write", "read"],
    };
    Some(Targets {
        items: paths
            .iter()
            .flat_map(|path| {
                let worktree = &worktree;
                actions.iter().map(move |action| Target {
                    action,
                    role: "gate worktree path",
                    path: worktree.join(path),
                    recursive: command != "explain",
                    descendants: Descendants::All,
                    follow: effect != Effect::Discard || *action == "read",
                })
            })
            .collect(),
        // An isolated Gate repository session or an unverified revision can
        // add effects. Listed operands establish exclusions, not authorization.
        complete: command == "explain" && paths.len() == 1 && paths[0] != ".",
        ..Targets::default()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nested_cwd_selects_the_project_only_until_it_encounters_another_checkout() {
        let temp = assert_fs::TempDir::new().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let grouped = root.join(".config");
        let nested = root.join("src");
        let damaged = root.join(".gate/worktrees/unfinished");
        for folder in [&grouped, &nested, &damaged, &root.join(".gate/state")] {
            std::fs::create_dir_all(folder).unwrap();
        }
        std::fs::write(grouped.join("gate.yml"), "version: 2\n").unwrap();
        std::fs::write(root.join(".gate/state/worktree.json"), "{}").unwrap();
        assert_eq!(
            project_worktree(&root, &grouped, "diff"),
            Some(root.clone())
        );
        assert_eq!(project_worktree(&root, &nested, "diff"), Some(root.clone()));
        assert_eq!(project_worktree(&root, &damaged, "diff"), None);
        std::fs::write(nested.join("gate.yml"), "version: 2\n").unwrap();
        assert_eq!(project_worktree(&root, &nested, "diff"), None);
        assert_eq!(
            project_worktree(&root, &nested, "discard"),
            Some(root.clone())
        );
        std::fs::create_dir_all(nested.join(".gate/state")).unwrap();
        std::fs::write(nested.join(".gate/state/worktree.json"), "{}").unwrap();
        assert_eq!(project_worktree(&root, &nested, "discard"), None);
    }

    #[test]
    fn discard_flags_and_literal_paths_have_distinct_roles() {
        for (args, expected) in [
            (
                &["discard", "-r", "private", "--dry-run", ".env"][..],
                Some(Effect::Read),
            ),
            (
                &["discard", "-r", "private", "--", "--dry-run"][..],
                Some(Effect::Discard),
            ),
            (&["discard", "-r", "--dry-run", ".env"][..], None),
            (&["discard", "--project=other", "--dry-run"][..], None),
            (&["diff", "--config", "other.yml", "--", ".env"][..], None),
            (&["explain", "--", ".env"][..], Some(Effect::Metadata)),
        ] {
            assert_eq!(
                inspect(args).map(|(effect, _, _)| effect),
                expected,
                "{args:?}"
            );
        }
    }

    #[test]
    fn gate_inspects_only_for_metadata_and_read_forms() {
        let words = |args: &[&str]| args.iter().map(|arg| (*arg).to_owned()).collect::<Vec<_>>();
        for allowed in [
            &["status"][..],
            &["status", "-r", "public"],
            &["explain", "--", "README.md"],
            &["diff", "--stat"],
            &["discard", "--dry-run", "--", "a.txt"],
            &["worktree", "list"],
            &["--json", "worktree", "status"],
            &["branch", "list", "-r", "public"],
            &["remote", "show", "-r", "public", "origin"],
            &["doctor"],
        ] {
            assert!(inspects_only(&words(allowed)), "{allowed:?}");
        }
        for rejected in [
            &["discard", "--", "a.txt"][..],
            &["commit", "-r", "public", "-m", "msg"],
            &["diff", "--output=out.diff"],
            &["status", "--project=other"],
            &["worktree", "add", "../acme"],
            &["worktree", "remove", "../acme"],
            &["branch", "remove", "-r", "public", "list"],
            &["remote", "add", "-r", "public", "origin", "../acme.git"],
        ] {
            assert!(!inspects_only(&words(rejected)), "{rejected:?}");
        }
    }
}
