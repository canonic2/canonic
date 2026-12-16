//! Goals for command, terminal and MCP targets.
//!
//! A goal is a Markdown file with `goal` blocks, or `console` blocks that are
//! transcripts (see [`markdown`]). Each goal runs in one isolated run root
//! seeded from its fixture; its steps share the root, the environment and the
//! current directory.

pub(crate) mod arguments;
mod element;
pub(crate) mod markdown;
mod page;
pub(crate) mod run;
pub(crate) mod syntax;

use crate::error::{Error, Result};
use arguments::Inputs;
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

/// Reads and parses one goal file with the values `inputs` offers.
pub(crate) fn load(path: &Path, inputs: &Inputs) -> Result<syntax::Goal> {
    if is_legacy(path) {
        return Err(Error::new(
            "GOAL_FORMAT",
            format!(
                "{}: goals are Markdown files; rename this one to `.md`, put its steps in a `goal` block and each `-- PATH --` section in its own block marked `file=PATH`",
                path.display()
            ),
        )
        .details(serde_json::json!({"path":path,"line":1})));
    }
    markdown::parse(&read(path)?, inputs).map_err(|error| {
        Error::new(
            "GOAL_SYNTAX",
            format!("{}:{}: {}", path.display(), error.line, error.message),
        )
        .details(serde_json::json!({"path":path,"line":error.line}))
    })
}

/// The tags of the goal at `path`, whether or not it can run. `None` when
/// the file cannot say, so a tag filter never hides a broken goal.
pub(crate) fn tags(path: &Path) -> Option<Vec<String>> {
    if is_legacy(path) {
        return None;
    }
    markdown::tags(&read(path).ok()?)
}

/// The arguments the goal at `path` declares. `None` when the file cannot
/// say.
pub(crate) fn declared_arguments(path: &Path) -> Option<Vec<String>> {
    markdown::arguments(&read(path).ok()?)
}

fn has_extension(path: &Path, extension: &str) -> bool {
    path.extension().and_then(|e| e.to_str()) == Some(extension)
}

/// Whether `path` is a goal in the format Testrun 0.23 read. It is found and
/// fails, so an upgraded project never loses a check without noticing.
fn is_legacy(path: &Path) -> bool {
    has_extension(path, "goal")
}

/// Finds goal files: each path is a goal file or a directory searched
/// recursively for Markdown files with something to run. Snapshot and dot
/// directories are skipped.
pub(crate) fn discover(root: &Path, paths: &[String]) -> Result<Vec<PathBuf>> {
    let mut found = Vec::new();
    for path in paths {
        let full = root.join(path);
        if full.is_file() {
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
                // A file that cannot be read may be a goal: it runs, and fails
                // saying why.
                } else if is_legacy(&path)
                    || (has_extension(&path, "md")
                        && read(&path).map_or(true, |text| markdown::is_goal(&text)))
                {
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
                "No Markdown file in {} has a `goal` or `console` block; add a goal, or set `goals.paths` in testrun.yml",
                paths.join(", ")
            ),
        ));
    }
    found.sort();
    found.dedup();
    Ok(found)
}

/// A goal file holding `steps`, for tests; the first step is on line 2.
#[cfg(test)]
pub(crate) fn document(steps: &str) -> String {
    format!("```goal\n{steps}```\n")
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
                let goal = load(&path, &inputs).unwrap();
                assert!(!goal.steps.is_empty(), "{}", path.display());
            }
        }
        assert!(applications >= 10);
    }

    #[test]
    fn discovers_goals_and_transcripts() {
        let dir = tempfile::tempdir().unwrap();
        let goals = dir.path().join("goals");
        std::fs::create_dir_all(goals.join("snapshots/init")).unwrap();
        std::fs::write(goals.join("init.md"), document("run acme\n")).unwrap();
        std::fs::write(goals.join("snapshots/init/x.md"), document("run acme\n")).unwrap();
        std::fs::write(
            goals.join("guide.md"),
            "# Guide\n\n```console\n$ acme --version\nacme 1.0\n```\n",
        )
        .unwrap();
        std::fs::write(goals.join("notes.md"), "# Notes\n").unwrap();
        std::fs::write(goals.join("old.goal"), "run acme\n").unwrap();
        let found = discover(dir.path(), &["goals".into()]).unwrap();
        let names: Vec<_> = found
            .iter()
            .map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, ["guide.md", "init.md", "old.goal"]);
        let inputs = Inputs::default();
        assert_eq!(load(&found[0], &inputs).unwrap().steps.len(), 3);
        // The earlier format is found so that it fails with its replacement.
        let legacy = load(&found[2], &inputs).unwrap_err();
        assert_eq!(legacy.code, "GOAL_FORMAT");
        std::fs::create_dir(dir.path().join("empty")).unwrap();
        for path in ["missing", "empty"] {
            assert_eq!(
                discover(dir.path(), &[path.into()]).unwrap_err().code,
                "GOALS_NOT_FOUND"
            );
        }
        // A goal that cannot be read is found, so that it fails.
        std::fs::write(dir.path().join("empty/latin.md"), b"caf\xe9\n").unwrap();
        let found = discover(dir.path(), &["empty".into()]).unwrap();
        assert_eq!(load(&found[0], &inputs).unwrap_err().code, "GOAL_READ");
    }
}
