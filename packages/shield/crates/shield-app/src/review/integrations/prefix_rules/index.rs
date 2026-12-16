//! Read-only Git index check before publishing a machine-local Codex projection.
use super::Error;
use std::{
    collections::{BTreeMap, BTreeSet},
    io::{self, Read as _},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::{Duration, Instant},
};

const TRACKED: &str = "Codex rules file is tracked. Remove .codex/rules/shield.rules from the Git index, then run shield mcp setup";
const UNVERIFIED: &str = "Cannot verify the Git index for .codex/rules/shield.rules. Check the repository metadata and Git version, then run shield mcp setup";
const MAX_LISTING_BYTES: usize = 16 * 1024 * 1024;

pub(in crate::review) fn require_untracked(root: &Path, destination: &str) -> Result<(), Error> {
    match is_tracked(root, destination) {
        Ok(false) => Ok(()),
        Ok(true) => Err(Error::Invalid(TRACKED)),
        Err(_) => Err(Error::Invalid(UNVERIFIED)),
    }
}

fn is_tracked(root: &Path, destination: &str) -> io::Result<bool> {
    let destination = root.join(destination);
    let deadline = Instant::now() + Duration::from_secs(2);
    let mut verified_git = false;
    for worktree in root.ancestors() {
        let directories = git_directories(worktree)?;
        if directories.is_empty() {
            continue;
        }
        if !verified_git {
            verify_git_version(deadline)?;
            verified_git = true;
        }
        let path = relative_path(worktree, &destination)?;
        for git_dir in directories {
            if indexed(worktree, &git_dir, &path, deadline)? {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

/// The `destinations`, relative to `root`, that Git leaves out of every
/// commit: each repository of the nearest work tree holding `root` ignores
/// them and none tracks them, asked once per repository. A folder outside
/// Git, or an answer Shield cannot verify, ignores nothing.
pub(in crate::review) fn ignored(root: &Path, destinations: &[&str]) -> BTreeSet<String> {
    ignored_by_every_repository(root, destinations).unwrap_or_default()
}

fn ignored_by_every_repository(root: &Path, destinations: &[&str]) -> io::Result<BTreeSet<String>> {
    let deadline = Instant::now() + Duration::from_secs(2);
    for worktree in root.ancestors() {
        let directories = git_directories(worktree)?;
        if directories.is_empty() {
            continue;
        }
        verify_git_version(deadline)?;
        // Each destination, by its path in the work tree.
        let paths = destinations
            .iter()
            .map(|file| {
                Ok((
                    relative_path(worktree, &root.join(file))?,
                    (*file).to_owned(),
                ))
            })
            .collect::<io::Result<BTreeMap<String, String>>>()?;
        let mut ignored: BTreeSet<&String> = paths.keys().collect();
        for git_dir in directories {
            let mut command = git_command()?;
            // Git resolves the paths from its working folder.
            command.current_dir(worktree);
            #[cfg(windows)]
            let (git_dir, worktree) = (
                shield_native::windows_git_path(&git_dir)
                    .map_err(|_| io::Error::other(UNVERIFIED))?,
                shield_native::windows_git_path(worktree)
                    .map_err(|_| io::Error::other(UNVERIFIED))?,
            );
            command
                .arg("--git-dir")
                .arg(git_dir)
                .arg("--work-tree")
                .arg(worktree)
                // A tracked file is never reported, so it counts as committed.
                .args(["check-ignore", "--"])
                .args(paths.keys());
            // Exit 0 lists the ignored paths, one per line; exit 1: none.
            let listing = run_with(command, deadline, &[0, 1])?;
            let listing = std::str::from_utf8(&listing).map_err(io::Error::other)?;
            let reported: BTreeSet<&str> = listing.lines().collect();
            ignored.retain(|path| reported.contains(path.as_str()));
        }
        return Ok(ignored
            .into_iter()
            .map(|path| paths[path].clone())
            .collect());
    }
    Ok(BTreeSet::new())
}

fn relative_path(worktree: &Path, destination: &Path) -> io::Result<String> {
    Ok(destination
        .strip_prefix(worktree)
        .map_err(io::Error::other)?
        .components()
        .map(|part| part.as_os_str().to_str())
        .collect::<Option<Vec<_>>>()
        .ok_or_else(|| io::Error::other(UNVERIFIED))?
        .join("/"))
}

fn git_directories(worktree: &Path) -> io::Result<Vec<PathBuf>> {
    let mut directories = Vec::new();
    let dot_git = worktree.join(".git");
    if git_entry_exists(&dot_git)? {
        directories.push(dot_git);
    }
    // A combined Gate worktree's repositories keep separate indexes.
    let entries = match std::fs::read_dir(worktree.join(".gate/repos")) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(directories),
        Err(error) => return Err(error),
    };
    for (index, entry) in entries.enumerate() {
        if index == 64 {
            return Err(io::Error::other(UNVERIFIED));
        }
        let dot_git = entry?.path().join(".git");
        if git_entry_exists(&dot_git)? {
            directories.push(dot_git);
        }
    }
    Ok(directories)
}

fn git_entry_exists(path: &Path) -> io::Result<bool> {
    match path.symlink_metadata() {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

fn indexed(worktree: &Path, git_dir: &Path, path: &str, deadline: Instant) -> io::Result<bool> {
    let mut command = git_command()?;
    #[cfg(windows)]
    let (git_dir, worktree) = (
        shield_native::windows_git_path(git_dir).map_err(|_| io::Error::other(UNVERIFIED))?,
        shield_native::windows_git_path(worktree).map_err(|_| io::Error::other(UNVERIFIED))?,
    );
    command
        .arg("--git-dir")
        .arg(git_dir)
        .arg("--work-tree")
        .arg(worktree)
        // Read sparse directory entries as recorded. Expanding them can read
        // missing trees and cause Git to fetch or write objects.
        .args(["ls-files", "--cached", "--sparse", "-z"]);
    classify_listing(&run(command, deadline)?, path.as_bytes())
}

fn verify_git_version(deadline: Instant) -> io::Result<()> {
    let mut command = git_command()?;
    command.arg("version");
    let output = run(command, deadline)?;
    let mut parts = std::str::from_utf8(&output)
        .ok()
        .and_then(|line| line.strip_prefix("git version "))
        .ok_or_else(|| io::Error::other(UNVERIFIED))?
        .split('.')
        .map(str::parse::<u32>);
    // Older Git versions can expand the index before rejecting --sparse.
    if matches!((parts.next(), parts.next()), (Some(Ok(major)), Some(Ok(minor))) if (major, minor) >= (2, 35))
    {
        Ok(())
    } else {
        Err(io::Error::other(UNVERIFIED))
    }
}

fn git_command() -> io::Result<Command> {
    #[cfg(not(windows))]
    let (mut command, null) = {
        let executable = Path::new(shield_native::GIT_EXECUTABLE);
        if !executable.metadata()?.is_file() {
            return Err(io::Error::other(UNVERIFIED));
        }
        let mut git = Command::new(executable);
        git.env_clear().current_dir("/");
        (git, "/dev/null")
    };
    #[cfg(windows)]
    let (mut command, null) = (
        shield_native::windows_git_command().map_err(|_| io::Error::other(UNVERIFIED))?,
        "NUL",
    );
    command
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", null)
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_ALLOW_PROTOCOL", "")
        .env("GIT_NO_LAZY_FETCH", "1")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    command.args(shield_native::GIT_SETTINGS.map(|setting| setting.replace("/dev/null", null)));
    #[cfg(not(windows))]
    command.args(shield_native::GIT_SETTINGS);
    Ok(command)
}

fn run(command: Command, deadline: Instant) -> io::Result<Vec<u8>> {
    run_with(command, deadline, &[0])
}

/// Runs Git and returns its output. An exit status outside `accepted`, any
/// diagnostic or an oversized output is unverified.
fn run_with(mut command: Command, deadline: Instant, accepted: &[i32]) -> io::Result<Vec<u8>> {
    if Instant::now() >= deadline {
        return Err(io::Error::other(UNVERIFIED));
    }
    let mut child = command.spawn()?;
    let stdout = child.stdout.take().expect("piped Git stdout");
    let mut stderr = child.stderr.take().expect("piped Git stderr");
    let listing = std::thread::spawn(move || {
        let mut bytes = Vec::new();
        stdout
            .take(MAX_LISTING_BYTES as u64 + 1)
            .read_to_end(&mut bytes)?;
        Ok::<_, io::Error>(bytes)
    });
    let diagnostic = std::thread::spawn(move || stderr.read(&mut [0]));
    let code = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status.code(),
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(2)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
        }
    };
    let success = code.is_some_and(|code| accepted.contains(&code));
    let listing = listing.join().map_err(|_| io::Error::other(UNVERIFIED))??;
    let diagnostic = diagnostic
        .join()
        .map_err(|_| io::Error::other(UNVERIFIED))??;
    if !success || diagnostic != 0 || listing.len() > MAX_LISTING_BYTES {
        return Err(io::Error::other(UNVERIFIED));
    }
    Ok(listing)
}

fn classify_listing(listing: &[u8], path: &[u8]) -> io::Result<bool> {
    if !listing.is_empty() && !listing.ends_with(b"\0") {
        return Err(io::Error::other(UNVERIFIED));
    }
    for entry in listing.split(|&byte| byte == 0) {
        if entry.eq_ignore_ascii_case(path) {
            return Ok(true);
        }
        if entry.ends_with(b"/")
            && path
                .get(..entry.len())
                .is_some_and(|prefix| prefix.eq_ignore_ascii_case(entry))
        {
            return Err(io::Error::other(
                "sparse index directory covers the Codex rules file",
            ));
        }
    }
    Ok(false)
}
