//! Expands copy patterns in a source checkout and copies one match into a
//! workspace through a temporary sibling, cloning where the filesystem allows.

use super::patterns;
use serde::{Deserialize, Serialize};
use std::{
    fs,
    path::Path,
    process::{Child, ChildStderr, Command, Stdio},
    time::Duration,
};

/// What happened to one match, or to a pattern without matches.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Outcome {
    /// Not yet copied, or interrupted before its outcome was saved.
    Pending,
    Cloned,
    Copied,
    Missing,
    NotIgnored,
    DestinationExists,
    UnsupportedKind,
    Failed,
    Cancelled,
}

impl Outcome {
    pub(crate) fn finished(self) -> bool {
        self != Self::Pending
    }
}

/// One match of a frozen pattern and its outcome, saved on the workspace record.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Copy {
    pub(crate) pattern: String,
    /// The checkout-relative match; absent for a pattern-level outcome.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) path: Option<String>,
    pub(crate) outcome: Outcome,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) message: Option<String>,
}

/// Maximum retained matches per pattern; one additional match detects overflow.
pub(crate) const MAX_MATCHES: usize = 256;

/// The source paths each pattern matches, without following parent symlinks.
/// Stops at the first match beyond the per-pattern limit, recording one
/// pathless failure summary instead of the remaining matches.
pub(crate) fn expand(source: &Path, patterns: &[String]) -> std::io::Result<Vec<Copy>> {
    let mut copies = Vec::new();
    for pattern in patterns {
        let segments: Vec<_> = pattern.split('/').collect();
        let mut found = Vec::new();
        let overflow = expand_paths(source, "", &segments, &mut found)?;
        if overflow {
            found.pop();
        }
        found.sort();
        if found.is_empty() {
            copies.push(Copy {
                pattern: pattern.clone(),
                path: None,
                outcome: Outcome::Missing,
                message: None,
            });
        }
        copies.extend(found.into_iter().map(|path| Copy {
            pattern: pattern.clone(),
            path: Some(path),
            outcome: Outcome::Pending,
            message: None,
        }));
        if overflow {
            copies.push(Copy {
                pattern: pattern.clone(),
                path: None,
                outcome: Outcome::Failed,
                message: Some(format!(
                    "more than {MAX_MATCHES} matches; remaining matches were not expanded; narrow the copy pattern"
                )),
            });
        }
    }
    Ok(copies)
}

/// Walks one pattern depth-first, retaining at most the limit plus its sentinel.
/// A true result stops every enclosing directory iterator immediately.
fn expand_paths(
    source: &Path,
    path: &str,
    segments: &[&str],
    found: &mut Vec<String>,
) -> std::io::Result<bool> {
    let metadata = match fs::symlink_metadata(source.join(path)) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error),
    };
    let Some((segment, rest)) = segments.split_first() else {
        #[cfg(test)]
        tests::MATCHES.with(|count| count.set(count.get() + 1));
        found.push(path.to_owned());
        return Ok(found.len() > MAX_MATCHES);
    };
    if !metadata.is_dir() {
        return Ok(false);
    }
    let child = |name: &str| {
        if path.is_empty() {
            name.to_owned()
        } else {
            format!("{path}/{name}")
        }
    };
    if !segment.contains('*') {
        return expand_paths(source, &child(segment), rest, found);
    }
    for entry in fs::read_dir(source.join(path))? {
        if let Ok(name) = entry?.file_name().into_string()
            && !patterns::metadata(&name)
            && patterns::segment(segment, &name)
            && expand_paths(source, &child(&name), rest, found)?
        {
            return Ok(true);
        }
    }
    Ok(false)
}

/// The temporary sibling for match `index` of `operation`.
pub(crate) fn temporary(path: &str, operation: &str, index: usize) -> String {
    let name = format!("{}{operation}-{index}", patterns::TEMPORARY_PREFIX);
    match path.rsplit_once('/') {
        Some((parent, _)) => format!("{parent}/{name}"),
        None => name,
    }
}

/// Atomically moves a complete entry without replacing an existing name.
/// Unsupported kernels or filesystems fail rather than falling back to rename.
#[cfg(any(target_os = "macos", target_os = "linux"))]
pub(crate) fn rename_noreplace(staged: &Path, target: &Path) -> std::io::Result<()> {
    use rustix::fs::{CWD, RenameFlags, renameat_with};
    renameat_with(CWD, staged, CWD, target, RenameFlags::NOREPLACE).map_err(Into::into)
}

/// Windows persistence uses `MoveFileExW` without `MOVEFILE_REPLACE_EXISTING`.
#[cfg(windows)]
pub(crate) fn rename_noreplace(staged: &Path, target: &Path) -> std::io::Result<()> {
    tempfile::TempPath::try_from_path(staged)?
        .persist_noclobber(target)
        .map_err(|error| error.error)
}

/// A platform without exclusive placement cannot weaken the copy contract.
#[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
pub(crate) fn rename_noreplace(_: &Path, _: &Path) -> std::io::Result<()> {
    Err(std::io::Error::new(
        std::io::ErrorKind::Unsupported,
        "exclusive copy placement is unavailable on this platform",
    ))
}

/// Deletes a temporary path without following symlinks; absent is fine.
pub(crate) fn discard(path: &Path) -> std::io::Result<()> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_dir() => fs::remove_dir_all(path),
        Ok(_) => fs::remove_file(path),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
}

/// Deletes the recorded temporary path of an interrupted copy, relative to the
/// checkout `root`. Parent folders are checked first and never followed: when
/// one is now a symlink or not a folder, nothing is deleted and this returns
/// `false`, since the path could otherwise resolve outside the checkout.
pub(crate) fn discard_within(root: &Path, temporary: &str) -> std::io::Result<bool> {
    let parent = temporary.rsplit_once('/').map_or("", |(parent, _)| parent);
    let mut current = root.to_owned();
    for part in parent.split('/').filter(|part| !part.is_empty()) {
        if matches!(part, "." | "..") {
            return Ok(false);
        }
        current.push(part);
        match fs::symlink_metadata(&current) {
            Ok(metadata) if metadata.is_dir() => {}
            Ok(_) => return Ok(false),
            // An absent parent holds no temporary path to delete.
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(true),
            Err(error) => return Err(error),
        }
    }
    discard(&root.join(temporary))?;
    Ok(true)
}

/// Why one attempt stopped without a copy.
pub(crate) enum Stopped {
    Cancelled,
    Failed(String),
}

fn command(clone: bool, source: &Path, target: &Path) -> Command {
    let mut command = Command::new("/bin/cp");
    if cfg!(target_os = "macos") {
        if clone {
            command.arg("-c");
        }
        command.arg("-pR");
    } else {
        command.args(["-pR", "--reflink=auto"]);
    }
    command
        .arg("--")
        .arg(source)
        .arg(target)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    command
}

/// Bytes of a failed copy's error output kept as its diagnostic.
const DIAGNOSTIC_BYTES: usize = 16 * 1024;

/// Reads a child's error output to its end on another thread, keeping the
/// first [`DIAGNOSTIC_BYTES`], so a child with many errors never blocks on a
/// full pipe.
fn drain(stderr: Option<ChildStderr>) -> Option<std::thread::JoinHandle<Vec<u8>>> {
    stderr.map(|mut stderr| {
        std::thread::spawn(move || {
            let mut kept = Vec::new();
            let mut buffer = [0; 8192];
            loop {
                match std::io::Read::read(&mut stderr, &mut buffer) {
                    Ok(0) | Err(_) => return kept,
                    Ok(count) => {
                        let room = DIAGNOSTIC_BYTES.saturating_sub(kept.len());
                        kept.extend_from_slice(&buffer[..count.min(room)]);
                    }
                }
            }
        })
    })
}

/// Waits for `child`, stopping it when `cancelled` reports true. Error output
/// is drained throughout; a failure keeps its bounded beginning.
fn wait(mut child: Child, cancelled: &dyn Fn() -> bool) -> Result<(), Stopped> {
    let reader = drain(child.stderr.take());
    let collected = |reader: Option<std::thread::JoinHandle<Vec<u8>>>| {
        reader
            .and_then(|reader| reader.join().ok())
            .map_or_default(|bytes| String::from_utf8_lossy(&bytes).into_owned())
    };
    loop {
        match child.try_wait() {
            Ok(Some(status)) if status.success() => {
                collected(reader);
                return Ok(());
            }
            Ok(Some(status)) => {
                let message = collected(reader);
                return Err(Stopped::Failed(crate::workspaces::model::one_line(
                    &format!("cp exited with {status}: {message}"),
                    1024,
                )));
            }
            Ok(None) => {}
            Err(error) => {
                let _ = child.kill();
                let _ = child.wait();
                collected(reader);
                return Err(Stopped::Failed(error.to_string()));
            }
        }
        if cancelled() {
            let _ = child.kill();
            let _ = child.wait();
            collected(reader);
            return Err(Stopped::Cancelled);
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Copies `source` to the absent `target`. On macOS the first attempt clones
/// the whole tree with one `clonefile(2)` call, the second clones file by file
/// with `cp -c`; after each failure the partial target is deleted, and a full
/// copy is the last attempt. Returns `Cloned` or `Copied`.
pub(crate) fn copy(
    source: &Path,
    target: &Path,
    cancelled: &dyn Fn() -> bool,
) -> Result<Outcome, Stopped> {
    let _traced = crate::interface::trace::span("copy.path");
    #[cfg(target_os = "macos")]
    {
        // One kernel call that cannot be interrupted; cancellation is checked
        // before it and bounds the `cp` fallbacks.
        if cancelled() {
            return Err(Stopped::Cancelled);
        }
        if super::clone::clone(source, target).is_ok() {
            return Ok(Outcome::Cloned);
        }
        discard(target).map_err(|error| Stopped::Failed(error.to_string()))?;
    }
    let attempts: &[bool] = if cfg!(target_os = "macos") {
        &[true, false]
    } else {
        &[false]
    };
    let mut failure = String::new();
    for &clone in attempts {
        let child = command(clone, source, target)
            .spawn()
            .map_err(|error| Stopped::Failed(format!("cp could not start: {error}")))?;
        crate::interface::trace::spawned(std::ffi::OsStr::new("cp"));
        match wait(child, cancelled) {
            Ok(()) => {
                return Ok(if clone {
                    Outcome::Cloned
                } else {
                    Outcome::Copied
                });
            }
            Err(Stopped::Cancelled) => {
                discard(target).map_err(|error| Stopped::Failed(error.to_string()))?;
                return Err(Stopped::Cancelled);
            }
            Err(Stopped::Failed(message)) => {
                discard(target).map_err(|error| Stopped::Failed(error.to_string()))?;
                failure = message;
            }
        }
    }
    Err(Stopped::Failed(failure))
}

#[cfg(test)]
mod tests {
    use super::*;
    use assert_fs::TempDir;

    thread_local! {
        pub(super) static MATCHES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    }

    #[test]
    fn expansion_stops_at_the_overflow_match_and_summarizes_each_pattern() {
        let temp = TempDir::new().unwrap();
        for index in 0..MAX_MATCHES {
            let folder = temp.path().join(format!("cache/{index:03}"));
            fs::create_dir_all(&folder).unwrap();
            fs::write(folder.join("entry"), "cached").unwrap();
        }
        MATCHES.with(|count| count.set(0));
        let exact = expand(temp.path(), &["cache/*/entry".into()]).unwrap();
        assert_eq!(MATCHES.with(std::cell::Cell::get), MAX_MATCHES);
        assert_eq!(exact.len(), MAX_MATCHES);
        assert!(exact.iter().all(|copy| copy.outcome == Outcome::Pending));
        for index in MAX_MATCHES..MAX_MATCHES + 40 {
            let folder = temp.path().join(format!("cache/{index:03}"));
            fs::create_dir_all(&folder).unwrap();
            fs::write(folder.join("entry"), "cached").unwrap();
        }
        MATCHES.with(|count| count.set(0));
        let copies = expand(
            temp.path(),
            &[
                "cache/*/entry".into(),
                "cache/*/e*".into(),
                "cache/000/entry".into(),
            ],
        )
        .unwrap();
        assert_eq!(
            MATCHES.with(std::cell::Cell::get),
            2 * (MAX_MATCHES + 1) + 1
        );
        assert_eq!(copies.len(), 2 * (MAX_MATCHES + 1) + 1);
        for rows in copies[..2 * (MAX_MATCHES + 1)]
            .as_chunks::<{ MAX_MATCHES + 1 }>()
            .0
        {
            assert!(
                rows[..MAX_MATCHES]
                    .iter()
                    .all(|copy| copy.path.is_some() && copy.outcome == Outcome::Pending)
            );
            let summary = &rows[MAX_MATCHES];
            assert_eq!(summary.path, None);
            assert_eq!(summary.outcome, Outcome::Failed);
            assert!(
                summary
                    .message
                    .as_deref()
                    .unwrap()
                    .contains("more than 256 matches")
            );
        }
        assert_eq!(
            copies.last().unwrap().path.as_deref(),
            Some("cache/000/entry")
        );
        assert_eq!(copies.last().unwrap().outcome, Outcome::Pending);
    }

    fn tree(root: &Path, files: &[&str]) {
        for file in files {
            let path = root.join(file);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, file).unwrap();
        }
    }

    #[test]
    fn expansion_matches_segments_skips_symlinked_parents_and_reports_missing_patterns() {
        let temp = TempDir::new().unwrap();
        let source = temp.path();
        tree(
            source,
            &[
                "node_modules/react/index.js",
                "apps/web/node_modules/a.js",
                "apps/admin/node_modules/b.js",
                "apps/docs/README.md",
                ".env",
            ],
        );
        #[cfg(unix)]
        std::os::unix::fs::symlink(source.join("apps/web"), source.join("apps/linked")).unwrap();
        let patterns = [
            "apps/*/node_modules".to_owned(),
            ".env".to_owned(),
            "vendor".to_owned(),
        ];
        let copies = expand(source, &patterns).unwrap();
        let found: Vec<_> = copies
            .iter()
            .map(|copy| (copy.path.as_deref(), copy.outcome))
            .collect();
        assert_eq!(
            found,
            [
                (Some("apps/admin/node_modules"), Outcome::Pending),
                (Some("apps/web/node_modules"), Outcome::Pending),
                (Some(".env"), Outcome::Pending),
                (None, Outcome::Missing),
            ]
        );
        assert_eq!(
            temporary("apps/web/node_modules", "op", 2),
            "apps/web/.hub-copy-op-2"
        );
        assert_eq!(temporary(".env", "op", 0), ".hub-copy-op-0");
    }

    #[test]
    fn wildcards_never_match_metadata_folders_in_any_letter_case() {
        let temp = TempDir::new().unwrap();
        tree(
            temp.path(),
            &[
                ".Hub/state",
                ".GIT/hooks/pre-commit",
                ".gate/repos/entry",
                ".GaTe/state",
                ".env",
            ],
        );
        let copies = expand(temp.path(), &[".*".to_owned()]).unwrap();
        let found: Vec<_> = copies.iter().map(|copy| copy.path.as_deref()).collect();
        assert_eq!(found, [Some(".env")]);
        tree(
            temp.path(),
            &[
                "apps/.gate/deps/private",
                "apps/.GATE/deps/private",
                "apps/web/deps/index",
            ],
        );
        let copies = expand(temp.path(), &["apps/*/deps".to_owned()]).unwrap();
        let found: Vec<_> = copies.iter().map(|copy| copy.path.as_deref()).collect();
        assert_eq!(found, [Some("apps/web/deps")]);
    }

    #[test]
    fn copies_trees_and_links_without_following_or_sharing_files() {
        let temp = TempDir::new().unwrap();
        let source = temp.path().join("source");
        tree(&source, &["deps/lib/index.js", "deps/README"]);
        #[cfg(unix)]
        std::os::unix::fs::symlink("/outside", source.join("deps/link")).unwrap();
        let target = temp.path().join("target");
        let outcome = copy(&source.join("deps"), &target, &|| false)
            .unwrap_or_else(|_| panic!("copy failed"));
        assert!(matches!(outcome, Outcome::Cloned | Outcome::Copied));
        assert_eq!(
            fs::read_to_string(target.join("lib/index.js")).unwrap(),
            "deps/lib/index.js"
        );
        #[cfg(unix)]
        assert_eq!(
            fs::read_link(target.join("link")).unwrap(),
            Path::new("/outside")
        );
        fs::write(target.join("README"), "workspace edit").unwrap();
        assert_eq!(
            fs::read_to_string(source.join("deps/README")).unwrap(),
            "deps/README"
        );
    }

    /// Temporary folders on macOS are APFS, so the native whole-tree clone runs.
    #[cfg(target_os = "macos")]
    #[test]
    fn macos_clones_trees_and_matched_symlinks_natively() {
        let temp = TempDir::new().unwrap();
        let source = temp.path().join("source");
        tree(&source, &["deps/a/b/index.js"]);
        std::os::unix::fs::symlink("deps", source.join("linked")).unwrap();
        let target = temp.path().join("tree");
        assert!(matches!(
            copy(&source.join("deps"), &target, &|| false),
            Ok(Outcome::Cloned)
        ));
        assert!(target.join("a/b/index.js").is_file());
        let link = temp.path().join("link");
        assert!(matches!(
            copy(&source.join("linked"), &link, &|| false),
            Ok(Outcome::Cloned)
        ));
        assert_eq!(fs::read_link(&link).unwrap(), Path::new("deps"));
    }

    #[cfg(unix)]
    #[test]
    fn recovery_never_deletes_through_a_parent_replaced_by_a_symlink() {
        let temp = TempDir::new().unwrap();
        let checkout = temp.path().join("checkout");
        let outside = temp.path().join("outside");
        let temporary = "apps/web/.hub-copy-op-0";
        tree(&outside, &[".hub-copy-op-0/keep.js"]);
        fs::create_dir_all(checkout.join("apps")).unwrap();
        std::os::unix::fs::symlink(&outside, checkout.join("apps/web")).unwrap();
        assert!(!discard_within(&checkout, temporary).unwrap());
        assert_eq!(
            fs::read_to_string(outside.join(".hub-copy-op-0/keep.js")).unwrap(),
            ".hub-copy-op-0/keep.js"
        );
        // A parent replaced by a file is refused the same way.
        fs::remove_file(checkout.join("apps/web")).unwrap();
        fs::write(checkout.join("apps/web"), "file").unwrap();
        assert!(!discard_within(&checkout, temporary).unwrap());
        // Real parents: the partial copy is deleted; a linked one is only unlinked.
        fs::remove_file(checkout.join("apps/web")).unwrap();
        tree(&checkout, &["apps/web/.hub-copy-op-0/partial.js"]);
        assert!(discard_within(&checkout, temporary).unwrap());
        assert!(!checkout.join(temporary).exists());
        std::os::unix::fs::symlink(&outside, checkout.join(temporary)).unwrap();
        assert!(discard_within(&checkout, temporary).unwrap());
        assert!(outside.join(".hub-copy-op-0/keep.js").exists());
        // An absent parent leaves nothing to delete.
        assert!(discard_within(&checkout, "lib/.hub-copy-op-1").unwrap());
    }

    #[test]
    fn error_output_beyond_pipe_capacity_never_blocks_the_copy() {
        // One MiB of errors, far beyond a pipe's capacity, then a failure.
        let child = Command::new("/bin/sh")
            .args(["-c", "head -c 1048576 /dev/zero | tr '\\0' e >&2; exit 1"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let (sender, receiver) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = sender.send(wait(child, &|| false));
        });
        let outcome = receiver
            .recv_timeout(Duration::from_secs(20))
            .expect("a child with a full error pipe must still finish");
        let Err(Stopped::Failed(message)) = outcome else {
            panic!("expected a failure");
        };
        assert!(message.starts_with("cp exited with"), "{message}");
        assert!(message.contains("eeee"), "{message}");
        assert!(message.chars().count() <= 1024);
    }

    #[test]
    fn a_cancelled_copy_leaves_no_temporary_path() {
        let temp = TempDir::new().unwrap();
        let source = temp.path().join("source");
        tree(&source, &["deps/index.js"]);
        let target = temp.path().join("target");
        assert!(matches!(
            copy(&source.join("deps"), &target, &|| true),
            Err(Stopped::Cancelled) | Ok(_)
        ));
        if target.exists() {
            // The copy finished before cancellation was observed.
            assert!(target.join("index.js").exists());
        }
        let missing = copy(&temp.path().join("absent"), &target.join("x"), &|| false);
        assert!(matches!(missing, Err(Stopped::Failed(_))));
        assert!(!target.join("x").exists());
    }
}
