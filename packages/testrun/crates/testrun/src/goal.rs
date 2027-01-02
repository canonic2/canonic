//! Workflow Kit goals run in isolated roots seeded from suite fixtures.

pub(crate) mod arguments;
mod page;
pub(crate) mod run;
mod workflow;

use crate::error::{Error, Result};
use arguments::Inputs;
use canonic_workflow_kit::Workflow;
use std::path::{Path, PathBuf};

/// Goal files a suite may hold at most.
const MAX_GOALS: usize = 10_000;

fn read(path: &Path) -> Result<String> {
    std::fs::read_to_string(path).map_err(|error| {
        Error::new(
            "GOAL_READ",
            format!("Cannot read {}: {error}", path.display()),
        )
    })
}

pub(crate) fn require_yaml(path: &Path) -> Result<()> {
    if yaml(path) {
        Ok(())
    } else {
        Err(Error::invalid(format!(
            "Expected a .yml or .yaml workflow at {}",
            path.display()
        )))
    }
}

fn load(
    root: &Path,
    path: &Path,
    inputs: &Inputs,
) -> std::result::Result<workflow::Prepared, Box<run::Failure>> {
    let source = require_yaml(path).and_then(|()| read(path)).map_err(|e| {
        Box::new(run::Failure {
            message: e.message,
            ..Default::default()
        })
    })?;
    workflow::load(root, source, inputs).map_err(|e| {
        Box::new(run::Failure {
            line: e.line,
            message: format!("{}:{}: {}", path.display(), e.line, e.message),
            ..Default::default()
        })
    })
}

fn metadata(path: &Path) -> Option<Workflow> {
    require_yaml(path).ok()?;
    Workflow::parse(&read(path).ok()?).ok()
}

pub(crate) fn tags(path: &Path) -> Option<Vec<String>> {
    Some(metadata(path)?.tags().to_vec())
}

pub(crate) fn declared_arguments(path: &Path) -> Option<Vec<String>> {
    Some(metadata(path)?.inputs().keys().cloned().collect())
}

fn yaml(path: &Path) -> bool {
    matches!(
        path.extension().and_then(|ext| ext.to_str()),
        Some("yml" | "yaml")
    )
}

/// Reports whether a slash-separated path is relative and has no `..` part.
pub(crate) fn safe_relative_path(path: &str) -> bool {
    !path.is_empty()
        && !path.starts_with('/')
        && !path.contains('\\')
        && !path.contains(':')
        && path
            .split('/')
            .all(|part| !part.is_empty() && part != "." && part != "..")
}

/// Validates a snapshot name: a relative path of safe segments.
pub(crate) fn snapshot_name(name: &str) -> std::result::Result<String, String> {
    if safe_relative_path(name)
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '/'))
    {
        Ok(name.to_owned())
    } else {
        Err(format!(
            "snapshot name `{name}` must use letters, digits, `-`, `_`, `.` and `/` segments"
        ))
    }
}

/// Discover workflows without opening unrelated files. A malformed YAML
/// document must reach the runner so the suite reports its failure.
pub(crate) fn discover(root: &Path, paths: &[String]) -> Result<Vec<PathBuf>> {
    let mut found = Vec::new();
    for path in paths {
        let full = root.join(path);
        if full.is_file() {
            require_yaml(&full)?;
            found.push(full);
            continue;
        }
        if !full.is_dir() {
            return Err(Error::new(
                "GOALS_NOT_FOUND",
                format!(
                    "{} is not a goal file or directory; name one, or set `goals.paths` in testrun.yml",
                    full.display()
                ),
            )
            .details(serde_json::json!({"path":full})));
        }
        let mut stack = vec![full];
        while let Some(dir) = stack.pop() {
            let Ok(entries) = std::fs::read_dir(&dir) else {
                continue;
            };
            for entry in entries.flatten() {
                let path = entry.path();
                let name = entry.file_name();
                if path.is_dir() {
                    if name != "snapshots" && !name.to_string_lossy().starts_with('.') {
                        stack.push(path);
                    }
                } else if yaml(&path) {
                    found.push(path);
                }
            }
            if found.len() > MAX_GOALS {
                return Err(Error::invalid(format!(
                    "More than {MAX_GOALS} goal files; narrow the goal paths"
                )));
            }
        }
    }
    if found.is_empty() {
        // Running nothing must not look like passing.
        return Err(Error::new(
            "GOALS_NOT_FOUND",
            format!(
                "No .yml or .yaml workflows found in {}. Check goals.paths in testrun.yml.",
                paths.join(", ")
            ),
        ));
    }
    found.sort();
    found.dedup();
    Ok(found)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fixture_apps_have_valid_discoverable_goals() {
        let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/apps");
        let inputs = Inputs::fixed(
            &[
                ("device", "android:Acme"),
                ("app", "com.example.acme.diagnostics"),
                ("controls", "/selected/acme-controls"),
                ("url", "http://127.0.0.1:4173"),
            ],
            &[],
        );
        let mut applications = 0;
        for entry in std::fs::read_dir(fixtures).unwrap() {
            let root = entry.unwrap().path();
            if !root.is_dir() {
                continue;
            }
            applications += 1;
            crate::configuration::projects::select(&root, "acme").unwrap();
            let found = discover(&root, &["goals".into()]).unwrap();
            for path in found {
                load(&root, &path, &inputs).unwrap().start().unwrap();
            }
        }
        assert!(applications >= 10);
    }

    #[test]
    fn only_workflows_are_discovered_and_explicit_files_require_yaml() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        for nested in ["snapshots", ".hidden", "nested"] {
            std::fs::create_dir(root.join(nested)).unwrap();
            std::fs::write(root.join(nested).join("run.yaml"), "invalid").unwrap();
        }
        std::fs::write(root.join("test.yml"), "invalid").unwrap();
        for file in ["readme.md", "old.goal", "no-extension"] {
            std::fs::write(root.join(file), "version: 1\nsteps: [{id: x, set: 1}]\n").unwrap();
            assert!(discover(root, &[file.into()]).is_err());
            assert!(declared_arguments(&root.join(file)).is_none());
        }
        let found = discover(root, &[".".into(), ".".into()]).unwrap();
        assert_eq!(found, [root.join("nested/run.yaml"), root.join("test.yml")]);
        assert_eq!(
            load(root, &found[0], &Inputs::default()).unwrap_err().line,
            1
        );
    }

    #[test]
    fn empty_workflow_directories_do_not_pass() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("notes.txt"), "notes").unwrap();
        assert_eq!(
            discover(dir.path(), &[".".into()]).unwrap_err().code,
            "GOALS_NOT_FOUND"
        );
    }
}
