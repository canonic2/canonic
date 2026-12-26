//! Snapshots and redaction for goal assertions.
//!
//! Output is redacted before any comparison: run paths become `[ROOT]`,
//! `[CWD]`, `[HOME]` and `[TMP]`, timestamps `[TIME]`, loopback addresses
//! `[LOCALHOST]`, and project patterns their own `[NAME]`. Line endings
//! normalize to `\n`; on Windows, separators to `/` and the `.exe` suffix to
//! nothing (written `[EXE]` in expected text). Expected text may use `[..]`
//! for any text within a line and a `...` line for any number of lines.
//!
//! Snapshots live beside each goal. YAML keeps the file extension in the
//! snapshot directory so same-stem goals cannot share a snapshot. A
//! missing or different snapshot fails the goal and writes
//! `<name>.snap.pending`, which `testrun snapshot accept` promotes. Updating
//! in place is refused under CI.

use crate::error::{Error, Result};
use regex::Regex;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex};

/// Placeholders Testrun defines; projects cannot redefine them.
pub(crate) const BUILT_IN: &[&str] = &[
    "[ROOT]",
    "[CWD]",
    "[HOME]",
    "[TMP]",
    HOST_HOME,
    "[EXE]",
    "[TIME]",
    "[LOCALHOST]",
    "[..]",
];

/// The placeholder for the host user's home directory, which results and
/// evidence never show.
pub(crate) const HOST_HOME: &str = "[HOST_HOME]";

/// The current account's home directory from the user database, which a
/// `HOME` override does not change.
#[cfg(unix)]
fn account_home() -> Option<PathBuf> {
    use std::os::unix::ffi::OsStrExt as _;
    let mut buffer = vec![0_u8; 4096];
    loop {
        // SAFETY: an all-zero passwd is a valid out-parameter of plain
        // pointers and integers.
        let mut entry: libc::passwd = unsafe { std::mem::zeroed() };
        let mut found = std::ptr::null_mut();
        // SAFETY: every pointer is valid for the call; the strings it fills
        // in point into `buffer`, which outlives their use below.
        let status = unsafe {
            libc::getpwuid_r(
                libc::getuid(),
                &raw mut entry,
                buffer.as_mut_ptr().cast(),
                buffer.len(),
                &raw mut found,
            )
        };
        if status == libc::ERANGE && buffer.len() < 1 << 20 {
            buffer.resize(buffer.len() * 2, 0);
            continue;
        }
        if status != 0 || found.is_null() || entry.pw_dir.is_null() {
            return None;
        }
        // SAFETY: getpwuid_r succeeded, so pw_dir is a NUL-terminated string
        // inside `buffer`.
        let dir = unsafe { std::ffi::CStr::from_ptr(entry.pw_dir) };
        let dir = PathBuf::from(std::ffi::OsStr::from_bytes(dir.to_bytes()));
        return dir.is_absolute().then_some(dir);
    }
}

#[cfg(not(unix))]
fn account_home() -> Option<PathBuf> {
    None
}

/// The suffix of a snapshot file and of its pending replacement.
pub(crate) const SUFFIX: &str = ".snap";
pub(crate) const PENDING: &str = ".snap.pending";

static TIME: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\b\d{4}-\d{2}-\d{2}[T ]\d{2}:\d{2}:\d{2}(?:\.\d+)?(?:Z|[+-]\d{2}:?\d{2})?")
        .expect("time pattern")
});
static LOCALHOST: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\b(?:127\.0\.0\.1|localhost|\[::1\]):\d{1,5}\b").expect("localhost pattern")
});
static EXE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)\.exe\b").expect("exe pattern"));

/// What output redaction replaces.
#[derive(Clone, Debug, Default)]
pub(crate) struct Redaction {
    paths: Vec<(String, String)>,
    patterns: Vec<(String, Regex)>,
}

impl Redaction {
    /// Starts with the project's `[NAME]: pattern` redactions. Patterns were
    /// validated with the configuration; an invalid one is skipped.
    pub(crate) fn new(patterns: &BTreeMap<String, String>) -> Self {
        Self {
            paths: Vec::new(),
            patterns: patterns
                .iter()
                .filter_map(|(name, pattern)| Some((name.clone(), Regex::new(pattern).ok()?)))
                .collect(),
        }
    }

    /// Replaces `path`, in every spelling the program may print, with
    /// `placeholder`.
    pub(crate) fn path(&mut self, placeholder: &str, path: &Path) {
        let mut spellings = vec![path.to_string_lossy().into_owned()];
        if let Ok(canonical) = path.canonicalize() {
            spellings.push(canonical.to_string_lossy().into_owned());
        }
        // macOS temporary paths print with and without /private.
        for spelling in spellings.clone() {
            if let Some(short) = spelling.strip_prefix("/private") {
                spellings.push(short.to_owned());
            }
            if cfg!(windows) {
                spellings.push(spelling.replace('\\', "/"));
            }
            // JSON escapes the separators of a Windows path.
            spellings.push(spelling.replace('\\', r"\\"));
        }
        for spelling in spellings {
            if spelling.len() > 1 && !self.paths.iter().any(|(_, s)| *s == spelling) {
                self.paths.push((placeholder.to_owned(), spelling));
            }
        }
        // Longer paths first, so `[CWD]` wins over the `[ROOT]` that holds it.
        self.paths
            .sort_by_key(|(_, spelling)| std::cmp::Reverse(spelling.len()));
    }

    /// Only the host user's home, for results that report real run paths.
    pub(crate) fn host_home() -> Self {
        let mut redaction = Self::default();
        redaction.add_host_home();
        redaction
    }

    /// Replaces the host user's home with `[HOST_HOME]`: `$HOME` and, when
    /// a caller overrode `HOME`, the account's home from the user database,
    /// which inherited values such as `PATH` still name. Run paths are
    /// longer, so they keep their own placeholders when the run root is
    /// inside the home directory.
    pub(crate) fn add_host_home(&mut self) {
        for home in dirs::home_dir().into_iter().chain(account_home()) {
            self.path(HOST_HOME, &home);
        }
    }

    /// Replaces only the paths in `text`.
    pub(crate) fn apply_paths(&self, text: &str) -> String {
        let mut text = text.to_owned();
        for (placeholder, spelling) in &self.paths {
            text = text.replace(spelling.as_str(), placeholder);
        }
        text
    }

    /// Replaces the paths in every string of `value`.
    pub(crate) fn apply_paths_to(&self, value: &mut serde_json::Value) {
        match value {
            serde_json::Value::String(text) => *text = self.apply_paths(text),
            serde_json::Value::Array(items) => {
                items.iter_mut().for_each(|item| self.apply_paths_to(item));
            }
            serde_json::Value::Object(fields) => {
                fields
                    .values_mut()
                    .for_each(|field| self.apply_paths_to(field));
            }
            _ => {}
        }
    }

    /// Redacts `text`.
    pub(crate) fn apply(&self, text: &str) -> String {
        let mut text = self.apply_paths(&text.replace("\r\n", "\n"));
        if cfg!(windows) {
            text = EXE.replace_all(&text, "").into_owned();
            text = text.replace('\\', "/");
        }
        text = TIME.replace_all(&text, "[TIME]").into_owned();
        text = LOCALHOST.replace_all(&text, "[LOCALHOST]").into_owned();
        for (placeholder, pattern) in &self.patterns {
            text = pattern
                .replace_all(&text, regex::NoExpand(placeholder))
                .into_owned();
        }
        text
    }
}

/// Normalizes expected text: line endings and the `[EXE]` placeholder, which
/// stands for the suffix redaction already removed.
fn expected_text(expected: &str) -> String {
    expected.replace("\r\n", "\n").replace("[EXE]", "")
}

fn line_matches(pattern: &str, line: &str) -> bool {
    if !pattern.contains("[..]") {
        return pattern == line;
    }
    let parts: Vec<&str> = pattern.split("[..]").collect();
    let (first, last) = (parts[0], parts[parts.len() - 1]);
    if !line.starts_with(first) || line.len() < first.len() + last.len() || !line.ends_with(last) {
        return false;
    }
    let mut rest = &line[first.len()..line.len() - last.len()];
    for part in &parts[1..parts.len() - 1] {
        match rest.find(part) {
            Some(at) => rest = &rest[at + part.len()..],
            None => return false,
        }
    }
    true
}

/// Whether `actual` matches `expected` with `[..]` and `...` wildcards.
pub(crate) fn matches(expected: &str, actual: &str) -> bool {
    let expected = expected_text(expected);
    let expected: Vec<&str> = expected.trim_end_matches('\n').split('\n').collect();
    let actual: Vec<&str> = actual.trim_end_matches('\n').split('\n').collect();
    // reachable[j]: expected[..i] can match actual[..j].
    let mut reachable = vec![false; actual.len() + 1];
    reachable[0] = true;
    for pattern in &expected {
        let mut next = vec![false; actual.len() + 1];
        if *pattern == "..." {
            let mut any = false;
            for j in 0..=actual.len() {
                any |= reachable[j];
                next[j] = any;
            }
        } else {
            for j in 0..actual.len() {
                if reachable[j] && line_matches(pattern, actual[j]) {
                    next[j + 1] = true;
                }
            }
        }
        reachable = next;
    }
    reachable[actual.len()]
}

/// A line diff of expected and actual text, limited for reports.
pub(crate) fn diff(expected: &str, actual: &str) -> String {
    const MAX_LINES: usize = 2000;
    let expected = expected_text(expected);
    let expected: Vec<&str> = expected
        .trim_end_matches('\n')
        .split('\n')
        .take(MAX_LINES)
        .collect();
    let actual: Vec<&str> = actual
        .trim_end_matches('\n')
        .split('\n')
        .take(MAX_LINES)
        .collect();
    let (n, m) = (expected.len(), actual.len());
    let mut lcs = vec![vec![0u32; m + 1]; n + 1];
    for i in (0..n).rev() {
        for j in (0..m).rev() {
            lcs[i][j] = if line_matches(expected[i], actual[j]) || expected[i] == "..." {
                lcs[i + 1][j + 1] + 1
            } else {
                lcs[i + 1][j].max(lcs[i][j + 1])
            };
        }
    }
    let mut out = String::from("--- expected\n+++ actual\n");
    let (mut i, mut j) = (0, 0);
    let mut shown = 0;
    while (i < n || j < m) && shown < 200 {
        if i < n && j < m && (line_matches(expected[i], actual[j]) || expected[i] == "...") {
            out.push_str(&format!(" {}\n", actual[j]));
            i += 1;
            j += 1;
        } else if i < n && (j == m || lcs[i + 1][j] >= lcs[i][j + 1]) {
            out.push_str(&format!("-{}\n", expected[i]));
            i += 1;
        } else {
            out.push_str(&format!("+{}\n", actual[j]));
            j += 1;
        }
        shown += 1;
    }
    if i < n || j < m {
        out.push_str("…\n");
    }
    out
}

/// Whether the process runs under CI, where snapshots never update in place.
pub(crate) fn under_ci() -> bool {
    std::env::var("CI").is_ok_and(|value| !value.is_empty() && value != "0" && value != "false")
}

/// How a snapshot check ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Outcome {
    Matched,
    /// Written in place because updating was requested.
    Updated,
    /// Missing: the pending file holds the new content.
    New(PathBuf),
    /// Different: the pending file holds the new content.
    Changed {
        pending: PathBuf,
        diff: String,
    },
}

/// The snapshots of one goal.
pub(crate) struct Store {
    dir: PathBuf,
    update: bool,
    used: Mutex<BTreeSet<String>>,
}

impl Store {
    /// The store for the goal at `goal`.
    pub(crate) fn for_goal(goal: &Path, update: bool) -> Self {
        let name = if crate::goal::yaml(goal) {
            goal.file_name()
        } else {
            goal.file_stem()
        };
        let dir = goal
            .parent()
            .unwrap_or(Path::new("."))
            .join("snapshots")
            .join(name.unwrap_or_default());
        Self {
            dir,
            update,
            used: Mutex::new(BTreeSet::new()),
        }
    }

    pub(crate) fn dir(&self) -> &Path {
        &self.dir
    }

    fn write(path: &Path, text: &str) -> Result<()> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|error| Error::new("SNAPSHOT_WRITE", error.to_string()))?;
        }
        std::fs::write(path, text).map_err(|error| {
            Error::new(
                "SNAPSHOT_WRITE",
                format!("Cannot write {}: {error}", path.display()),
            )
        })
    }

    /// Compares redacted `actual` with snapshot `name`.
    pub(crate) fn check(&self, name: &str, actual: &str) -> Result<Outcome> {
        self.used
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(name.to_owned());
        let path = self.dir.join(format!("{name}{SUFFIX}"));
        let pending = self.dir.join(format!("{name}{PENDING}"));
        let mut actual = actual.replace("\r\n", "\n");
        if !actual.ends_with('\n') {
            actual.push('\n');
        }
        let existing = std::fs::read_to_string(&path).ok();
        if let Some(expected) = &existing
            && matches(expected, &actual)
        {
            let _ = std::fs::remove_file(&pending);
            return Ok(Outcome::Matched);
        }
        if self.update {
            if under_ci() {
                return Err(Error::new(
                    "SNAPSHOT_UPDATE_REFUSED",
                    "Snapshots never update under CI; accept them locally",
                ));
            }
            Self::write(&path, &actual)?;
            let _ = std::fs::remove_file(&pending);
            return Ok(Outcome::Updated);
        }
        Self::write(&pending, &actual)?;
        Ok(match existing {
            None => Outcome::New(pending),
            Some(expected) => Outcome::Changed {
                diff: diff(&expected, &actual),
                pending,
            },
        })
    }

    /// Snapshot files no check used; a goal that ran every step fails on
    /// them so stale snapshots do not accumulate.
    pub(crate) fn unused(&self) -> Vec<String> {
        let used = self
            .used
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        list(&self.dir, SUFFIX)
            .into_iter()
            .filter(|name| !used.contains(name))
            .collect()
    }
}

/// Snapshot names under `dir` with `suffix`, including nested names.
fn list(dir: &Path, suffix: &str) -> Vec<String> {
    let mut names = Vec::new();
    let mut stack = vec![dir.to_owned()];
    while let Some(current) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&current) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else if let Ok(relative) = path.strip_prefix(dir) {
                let relative = relative.to_string_lossy().replace('\\', "/");
                if let Some(name) = relative.strip_suffix(suffix) {
                    names.push(name.to_owned());
                }
            }
        }
    }
    names.sort();
    names
}

/// Promotes pending snapshots of the goals under `goals`. With `names`,
/// only those snapshots.
pub(crate) fn accept(goal_files: &[PathBuf], names: &[String]) -> Result<Vec<PathBuf>> {
    let mut accepted = Vec::new();
    for goal in goal_files {
        let store = Store::for_goal(goal, false);
        for name in list(store.dir(), PENDING) {
            if !names.is_empty() && !names.contains(&name) {
                continue;
            }
            let pending = store.dir().join(format!("{name}{PENDING}"));
            let target = store.dir().join(format!("{name}{SUFFIX}"));
            std::fs::rename(&pending, &target).map_err(|error| {
                Error::new(
                    "SNAPSHOT_WRITE",
                    format!("Cannot accept {}: {error}", pending.display()),
                )
            })?;
            accepted.push(target);
        }
    }
    Ok(accepted)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redacts_paths_times_and_patterns() {
        let mut patterns = BTreeMap::new();
        patterns.insert("[VERSION]".to_owned(), r"\d+\.\d+\.\d+".to_owned());
        let mut redaction = Redaction::new(&patterns);
        redaction.path("[ROOT]", Path::new("/runs/abc"));
        redaction.path("[CWD]", Path::new("/runs/abc/work/app"));
        let text = redaction.apply("in /runs/abc/work/app and /runs/abc/tmp at 2026-01-02T03:04:05Z on localhost:4321 v1.2.3\r\n");
        assert_eq!(
            text,
            "in [CWD] and [ROOT]/tmp at [TIME] on [LOCALHOST] v[VERSION]\n"
        );
    }

    /// JSON writes each separator of a Windows path twice.
    #[test]
    fn redacts_windows_paths_inside_json() {
        let mut redaction = Redaction::default();
        redaction.path("[CWD]", Path::new(r"C:\runs\abc\work"));
        let text = serde_json::json!({"path":r"C:\runs\abc\work/main"}).to_string();
        assert_eq!(redaction.apply(&text), r#"{"path":"[CWD]/main"}"#);
    }

    /// The account's home from the user database is redacted even when
    /// `HOME` names somewhere else; `tests/integration/programs.rs` runs
    /// the binary with `HOME` overridden.
    #[cfg(unix)]
    #[test]
    fn the_account_home_is_redacted_whatever_home_says() {
        let home = account_home().expect("the account has a home directory");
        assert!(home.is_absolute(), "{}", home.display());
        let text = format!("PATH={}/.cargo/bin:/usr/bin", home.display());
        assert_eq!(
            Redaction::host_home().apply_paths(&text),
            "PATH=[HOST_HOME]/.cargo/bin:/usr/bin"
        );
    }

    #[test]
    fn host_home_is_replaced_in_every_result_string() {
        let mut redaction = Redaction::default();
        redaction.path(HOST_HOME, Path::new("/home/acme"));
        redaction.path("[ROOT]", Path::new("/home/acme/runs/1"));
        let mut value = serde_json::json!({
            "environment":{"PATH":"/home/acme/runs/1/bin:/home/acme/.cargo/bin:/usr/bin"},
            "argv":["/home/acme/bin/acme"],
            "count":3,
        });
        redaction.apply_paths_to(&mut value);
        assert_eq!(
            value,
            serde_json::json!({
                "environment":{"PATH":"[ROOT]/bin:[HOST_HOME]/.cargo/bin:/usr/bin"},
                "argv":["[HOST_HOME]/bin/acme"],
                "count":3,
            })
        );
        // Paths only: addresses and times stay as they are.
        assert_eq!(
            redaction.apply_paths("127.0.0.1:8080 /home/acme"),
            "127.0.0.1:8080 [HOST_HOME]"
        );
    }

    #[test]
    fn matches_wildcards() {
        assert!(matches("a [..] c\n", "a b b c"));
        assert!(matches("start\n...\nend\n", "start\nx\ny\nend\n"));
        assert!(matches("start\n...\nend", "start\nend"));
        assert!(!matches("a\nb\n", "a\nc\n"));
        assert!(matches("[..]", "anything"));
        assert!(!matches("x[..]y", "xy-"));
        assert!(diff("a\nb\n", "a\nc\n").contains("-b\n+c\n"));
    }

    #[test]
    fn writes_pending_and_accepts() {
        let dir = tempfile::tempdir().unwrap();
        let goal = dir.path().join("init.md");
        let store = Store::for_goal(&goal, false);
        assert!(matches!(
            store.check("help", "usage\n").unwrap(),
            Outcome::New(_)
        ));
        assert_eq!(accept(std::slice::from_ref(&goal), &[]).unwrap().len(), 1);
        let store = Store::for_goal(&goal, false);
        assert_eq!(store.check("help", "usage").unwrap(), Outcome::Matched);
        assert!(matches!(
            store.check("help", "other").unwrap(),
            Outcome::Changed { .. }
        ));
        std::fs::write(store.dir().join("stale.snap"), "x").unwrap();
        assert_eq!(store.unused(), ["stale"]);
    }
}
