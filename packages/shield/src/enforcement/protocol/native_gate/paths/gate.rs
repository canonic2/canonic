//! Gate's submitted staging and status paths at the native hook boundary.
use super::{Access, Finding, Guard, Protection, git, removal, resolve_existing, submitted_path};
use std::path::Path;

pub(super) fn access(arguments: &[&str], context: Option<(&Path, &Path)>) -> Access {
    let access = named_access(arguments);
    if access != Access::Write && context.is_some_and(|(root, cwd)| at_root(root, cwd)) {
        access
    } else {
        Access::Write
    }
}

fn at_root(root: &Path, cwd: &Path) -> bool {
    (root == cwd || resolve_existing(root) == resolve_existing(cwd)) && gate_config_at(root)
}

fn gate_config_at(root: &Path) -> bool {
    ["gate.yml", ".config/gate.yml"]
        .iter()
        .any(|file| root.join(file).is_file())
}

/// Gate resolves path operands from its worktree root, not a nested cwd.
/// Recognize ordinary index staging and metadata status from a known root.
fn named_access(arguments: &[&str]) -> Access {
    let arguments = arguments.strip_prefix(&["--json"]).unwrap_or(arguments);
    let Some((command, rest)) = arguments.split_first() else {
        return Access::Write;
    };
    let mut options = rest.iter().copied().take_while(|arg| *arg != "--");
    if *command == "status" {
        if options.any(|arg| matches!(arg.split('=').next(), Some("--project" | "--config"))) {
            return Access::Write;
        }
        return Access::Metadata;
    }
    if *command != "add" {
        return Access::Write;
    }
    // Force, patch input, path-list files and alternate roots retain the
    // conservative default. Ordinary staging honors the worktree's ignores.
    while let Some(arg) = options.next() {
        match arg {
            "-r" | "--repo" => {
                if options.next().is_none_or(|value| value.starts_with('-')) {
                    return Access::Write;
                }
            }
            "--json" | "-A" | "--all" | "-u" | "--update" | "-N" | "--intent-to-add" | "-n"
            | "--dry-run" | "--chmod=+x" | "--chmod=-x" => {}
            _ if arg.starts_with("--repo=") || !arg.starts_with('-') => {}
            _ => return Access::Write,
        }
    }
    Access::Index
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
    if alternate || !cwd_known || paths.is_empty() || !at_root(root, cwd) {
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
