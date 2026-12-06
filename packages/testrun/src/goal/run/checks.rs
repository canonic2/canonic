//! Assertion helpers: condition guards, text checks, tree and JSON
//! comparison.

use crate::goal::syntax::{Condition, TextCheck};
use crate::program::config::CliProject;
use crate::snapshot;
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::Path;

/// Whether a `[cond]` guard holds on this host for `project`.
pub(crate) fn holds(condition: &Condition, project: &CliProject) -> bool {
    let os = std::env::consts::OS;
    let argument = condition.argument.as_deref().unwrap_or_default();
    let value = match condition.name.as_str() {
        "exec" => {
            project.config.binaries.contains_key(argument)
                || crate::isolation::guard::which(argument).is_some()
        }
        "os" => os == argument,
        "unix" => cfg!(unix),
        "windows" => cfg!(windows),
        "macos" => os == "macos",
        "linux" => os == "linux",
        "env" => std::env::var_os(argument).is_some(),
        "guard" => crate::isolation::guard::availability().available,
        // Goals that need the network declare it in the allowlist.
        "net" => !project.config.environment.network.allow.is_empty(),
        "container" => ["docker", "podman"]
            .iter()
            .any(|r| crate::isolation::guard::which(r).is_some()),
        _ => false,
    };
    value != condition.negated
}

/// The result of one text check, before negation.
pub(crate) struct Checked {
    pub(crate) passed: bool,
    pub(crate) message: String,
    pub(crate) diff: Option<String>,
}

impl Checked {
    fn new(passed: bool, message: impl Into<String>) -> Self {
        Self {
            passed,
            message: message.into(),
            diff: None,
        }
    }
}

/// Checks redacted `actual` (None: the file does not exist).
/// `read_expected` reads an expected file named in the goal.
pub(crate) fn text(
    check: &TextCheck,
    what: &str,
    actual: Option<&str>,
    read_expected: impl Fn(&str) -> Option<String>,
) -> Checked {
    let Some(actual) = actual else {
        return Checked::new(false, format!("{what} does not exist"));
    };
    match check {
        TextCheck::Exists => Checked::new(true, format!("{what} exists")),
        TextCheck::Empty => Checked::new(actual.is_empty(), format!("{what} is not empty")),
        TextCheck::Contains(needle) => Checked::new(
            actual.contains(needle.as_str()),
            format!("{what} does not contain {needle:?}"),
        ),
        TextCheck::Matches(pattern) => match regex::Regex::new(&format!("(?m){pattern}")) {
            Ok(regex) => Checked::new(
                regex.is_match(actual),
                format!("{what} does not match {pattern:?}"),
            ),
            Err(error) => Checked::new(false, format!("invalid regular expression: {error}")),
        },
        TextCheck::EqualsFile(name) => match read_expected(name) {
            Some(expected) => equal(what, &expected, actual),
            None => Checked::new(false, format!("expected file {name} does not exist")),
        },
        TextCheck::EqualsText(expected) => equal(what, expected, actual),
        TextCheck::Snapshot(_) => Checked::new(false, "snapshots are checked by the runner"),
    }
}

fn equal(what: &str, expected: &str, actual: &str) -> Checked {
    if snapshot::matches(expected, actual) {
        Checked::new(true, format!("{what} matches"))
    } else {
        Checked {
            passed: false,
            message: format!("{what} differs from the expected text"),
            diff: Some(snapshot::diff(expected, actual)),
        }
    }
}

/// Files under `dir` by slash-separated relative path.
pub(crate) fn tree(dir: &Path) -> std::io::Result<BTreeMap<String, Vec<u8>>> {
    let mut files = BTreeMap::new();
    let mut stack = vec![dir.to_owned()];
    while let Some(current) = stack.pop() {
        for entry in std::fs::read_dir(&current)? {
            let entry = entry?;
            let path = entry.path();
            if entry.file_type()?.is_dir() {
                stack.push(path);
            } else if let Ok(relative) = path.strip_prefix(dir) {
                files.insert(
                    relative.to_string_lossy().replace('\\', "/"),
                    std::fs::read(&path)?,
                );
            }
        }
    }
    Ok(files)
}

/// Compares two trees; expected text files may use wildcards. Returns the
/// differences.
pub(crate) fn compare_trees(
    actual: &BTreeMap<String, Vec<u8>>,
    expected: &BTreeMap<String, Vec<u8>>,
    redact: impl Fn(&str) -> String,
) -> Vec<String> {
    let mut differences = Vec::new();
    for (path, want) in expected {
        match actual.get(path) {
            None => differences.push(format!("missing {path}")),
            Some(have) if have == want => {}
            Some(have) => match (std::str::from_utf8(want), std::str::from_utf8(have)) {
                (Ok(want), Ok(have)) if snapshot::matches(want, &redact(have)) => {}
                _ => differences.push(format!("different {path}")),
            },
        }
    }
    differences.extend(
        actual
            .keys()
            .filter(|path| !expected.contains_key(*path))
            .map(|path| format!("unexpected {path}")),
    );
    differences
}

/// Reads `pointer` of the JSON in `text`.
pub(crate) fn json_at(text: &str, pointer: &str) -> Result<Value, String> {
    let value: Value = serde_json::from_str(text.trim())
        .map_err(|error| format!("the output is not JSON: {error}"))?;
    value
        .pointer(pointer)
        .cloned()
        .ok_or_else(|| format!("no value at {pointer}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checks_text() {
        let none = |_: &str| None;
        assert!(
            text(
                &TextCheck::Contains("ok".into()),
                "stdout",
                Some("all ok"),
                none
            )
            .passed
        );
        assert!(
            !text(
                &TextCheck::Matches("^b$".into()),
                "stdout",
                Some("a\nc"),
                none
            )
            .passed
        );
        assert!(
            text(
                &TextCheck::Matches("^c$".into()),
                "stdout",
                Some("a\nc"),
                none
            )
            .passed
        );
        let differs = text(
            &TextCheck::EqualsText("a\n".into()),
            "stdout",
            Some("b\n"),
            none,
        );
        assert!(differs.diff.unwrap().contains("+b"));
        assert!(!text(&TextCheck::Exists, "file x", None, none).passed);
    }

    #[test]
    fn compares_trees_and_json() {
        let mut actual = BTreeMap::new();
        actual.insert("a.txt".to_owned(), b"made at /runs/1\n".to_vec());
        actual.insert("extra".to_owned(), Vec::new());
        let mut expected = BTreeMap::new();
        expected.insert("a.txt".to_owned(), b"made at [ROOT]\n".to_vec());
        expected.insert("b.txt".to_owned(), Vec::new());
        let differences = compare_trees(&actual, &expected, |t| t.replace("/runs/1", "[ROOT]"));
        assert_eq!(differences, ["missing b.txt", "unexpected extra"]);
        assert_eq!(json_at("{\"a\":[1,2]}", "/a/1").unwrap(), 2);
        assert!(json_at("nope", "").is_err());
    }
}
