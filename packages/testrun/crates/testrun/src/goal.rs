//! Goal files for command, terminal and MCP targets.
//!
//! A goal is a `.goal` file (see [`syntax`]) or a Markdown file whose
//! `console` blocks are transcripts (see [`markdown`]). Each goal runs in one
//! isolated run root seeded from its fixture; its steps share the root, the
//! environment and the current directory.

mod markdown;
pub(crate) mod run;
pub(crate) mod syntax;

use crate::error::{Error, Result};
use std::path::{Path, PathBuf};

/// Goal files a suite may hold at most.
const MAX_GOALS: usize = 10_000;

/// Reads and parses one goal file.
pub(crate) fn load(path: &Path) -> Result<syntax::Goal> {
    let text = std::fs::read_to_string(path).map_err(|error| {
        Error::new(
            "GOAL_READ",
            format!("Cannot read {}: {error}", path.display()),
        )
    })?;
    let parsed = if is_markdown(path) {
        markdown::parse(&text)
    } else {
        syntax::parse(&text)
    };
    parsed.map_err(|error| {
        Error::new(
            "GOAL_SYNTAX",
            format!("{}:{}: {}", path.display(), error.line, error.message),
        )
        .details(serde_json::json!({"path":path,"line":error.line}))
    })
}

fn is_markdown(path: &Path) -> bool {
    path.extension().and_then(|e| e.to_str()) == Some("md")
}

/// Whether a Markdown file holds at least one `console` transcript.
fn has_transcript(path: &Path) -> bool {
    std::fs::read_to_string(path).is_ok_and(|text| {
        text.lines()
            .any(|line| markdown::opens_transcript(line.trim()))
    })
}

/// Finds goal files: each path is a goal file or a directory searched
/// recursively for `.goal` files and Markdown files with transcripts.
/// Snapshot directories are skipped.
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
                format!("{} is not a goal file or directory", full.display()),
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
                } else if path.extension().and_then(|e| e.to_str()) == Some("goal")
                    || (is_markdown(&path) && has_transcript(&path))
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
    found.sort();
    found.dedup();
    Ok(found)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn discovers_goals_and_transcripts() {
        let dir = tempfile::tempdir().unwrap();
        let goals = dir.path().join("tests/goals");
        std::fs::create_dir_all(goals.join("snapshots/init")).unwrap();
        std::fs::write(goals.join("init.goal"), "run acme\n").unwrap();
        std::fs::write(goals.join("snapshots/init/x.goal"), "run acme\n").unwrap();
        std::fs::write(
            goals.join("guide.md"),
            "# Guide\n\n```console\n$ acme --version\nacme 1.0\n```\n",
        )
        .unwrap();
        std::fs::write(goals.join("notes.md"), "# Notes\n").unwrap();
        let found = discover(dir.path(), &["tests/goals".into()]).unwrap();
        let names: Vec<_> = found
            .iter()
            .map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, ["guide.md", "init.goal"]);
        assert_eq!(load(&found[0]).unwrap().steps.len(), 3);
        assert_eq!(
            discover(dir.path(), &["missing".into()]).unwrap_err().code,
            "GOALS_NOT_FOUND"
        );
    }
}
