//! Gate's submitted inspection and staging paths at the native hook boundary.
use super::{
    Access, Finding, Guard, Protection, git, inspect_path, removal, strictest, submitted_path,
};
use crate::location::gate::{Effect, inspect, project_worktree};
use std::path::Path;

pub(super) fn access(arguments: &[&str], context: Option<(&Path, &Path)>) -> Access {
    let located =
        |command| context.is_some_and(|(root, cwd)| project_worktree(root, cwd, command).is_some());
    if let Some((effect, command, _)) = inspect(arguments) {
        return match effect {
            Effect::Metadata if located(command) => Access::Metadata,
            Effect::Read if located(command) => Access::Diff,
            _ => Access::Write,
        };
    }
    if ordinary_staging(arguments) && located("add") {
        Access::Index
    } else {
        Access::Write
    }
}

fn ordinary_staging(arguments: &[&str]) -> bool {
    let arguments = arguments.strip_prefix(&["--json"]).unwrap_or(arguments);
    let ["add", rest @ ..] = arguments else {
        return false;
    };
    // Force, patch input, path-list files and alternate roots retain the
    // conservative default. Ordinary staging honors the worktree's ignores.
    let mut options = rest.iter().copied().take_while(|arg| *arg != "--");
    while let Some(arg) = options.next() {
        match arg {
            "-r" | "--repo" => {
                if options.next().is_none_or(|value| value.starts_with('-')) {
                    return false;
                }
            }
            "--json" | "-A" | "--all" | "-u" | "--update" | "-N" | "--intent-to-add" | "-n"
            | "--dry-run" | "--chmod=+x" | "--chmod=-x" => {}
            _ if arg.starts_with("--repo=") || !arg.starts_with('-') => {}
            _ => return false,
        }
    }
    true
}

pub(super) fn force_staging(
    mut arguments: &[&str],
    root: &Path,
    cwd: &Path,
    cwd_known: bool,
    guard: Guard<'_>,
) -> Finding {
    let mut alternate = false;
    let rest = loop {
        match arguments {
            ["--json", rest @ ..] => arguments = rest,
            ["--project" | "--config", _, rest @ ..] => {
                alternate = true;
                arguments = rest;
            }
            [option, rest @ ..]
                if option.starts_with("--project=") || option.starts_with("--config=") =>
            {
                alternate = true;
                arguments = rest;
            }
            ["add", rest @ ..] => break rest,
            _ => return (Protection::None, None),
        }
    };
    let Some(paths) = git::force_stage_paths(
        rest,
        &[
            "-r",
            "--repo",
            "--pathspec-from-file",
            "--project",
            "--config",
        ],
        &["--pathspec-from-file", "--project", "--config"],
    ) else {
        return (Protection::None, None);
    };
    // Gate resolves all operands from its worktree root. Unknown roots and
    // selectors read at execution time can reach protected files anywhere.
    if alternate || !cwd_known || paths.is_empty() || project_worktree(root, cwd, "add").is_none() {
        return (Protection::Blocked, None);
    }
    paths
        .into_iter()
        .map(|path| submitted_path(path, root))
        .find(|path| removal(path, root, guard))
        .map_or((Protection::None, None), |path| {
            (
                Protection::Blocked,
                Some(path.to_string_lossy().into_owned()),
            )
        })
}

pub(super) fn named_paths(
    arguments: &[&str],
    root: &Path,
    cwd: &Path,
    cwd_known: bool,
    guard: Guard<'_>,
) -> Finding {
    let Some((effect, command, paths)) = inspect(arguments) else {
        return (Protection::None, None);
    };
    let Some(worktree) = cwd_known
        .then(|| project_worktree(root, cwd, command))
        .flatten()
    else {
        return (Protection::None, None);
    };
    let access = match effect {
        Effect::Metadata => Access::Metadata,
        Effect::Read => Access::Diff,
        Effect::Discard => Access::Write,
    };
    // Fixed protections resolve aliases at the same root as the project policy.
    strictest(
        paths
            .into_iter()
            .map(|path| inspect_path(path, &worktree, guard, access)),
    )
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::review::path_access::PathAccess;
    use serde_json::json;

    #[test]
    fn gate_worktree_aliases_keep_staging_and_status_under_ordinary_policy() {
        let temp = assert_fs::TempDir::new().unwrap();
        let physical = temp.path().join("checkout");
        let alias = temp.path().join("alias");
        std::fs::create_dir(&physical).unwrap();
        std::fs::write(physical.join("gate.yml"), "version: 2\n").unwrap();
        std::os::unix::fs::symlink(&physical, &alias).unwrap();
        let outside = temp.path().join("external.txt");
        let guard = Guard {
            cache: None,
            allow: PathAccess::default(),
            working_files: None,
            project_reads: None,
        };
        for (root, cwd) in [(&alias, &physical), (&physical, &alias)] {
            let operation = json!({"cwd":cwd,"request":{"executable":"gate",
                "arguments":["add",".shield/config.yml"]}});
            assert_eq!(
                super::super::protection(&operation, root, cwd, guard, Access::Write).0,
                Protection::None
            );
            let status = json!({"cwd":cwd,"request":{"executable":"gate",
                "arguments":["status",outside]}});
            assert_eq!(
                super::super::outside(&status, root, cwd, &|_, _| true)
                    .unwrap()
                    .access,
                "read"
            );
            assert_eq!(
                force_staging(&["add", "-f", "example.txt"], root, cwd, true, guard).0,
                Protection::None
            );
        }
    }
}
