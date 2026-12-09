//! Read-only Git index check before publishing a machine-local Codex projection.
use super::Error;
use std::{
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
        let relative = destination
            .strip_prefix(worktree)
            .map_err(io::Error::other)?;
        let path = relative
            .components()
            .map(|part| part.as_os_str().to_str())
            .collect::<Option<Vec<_>>>()
            .ok_or_else(|| io::Error::other(UNVERIFIED))?
            .join("/");
        for git_dir in directories {
            if indexed(worktree, &git_dir, &path, deadline)? {
                return Ok(true);
            }
        }
    }
    Ok(false)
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
    let (mut command, null) = (windows_git()?, "NUL");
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

fn run(mut command: Command, deadline: Instant) -> io::Result<Vec<u8>> {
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
    let success = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status.success(),
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(2)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                break false;
            }
        }
    };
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

#[cfg(windows)]
fn windows_git() -> io::Result<Command> {
    let system =
        PathBuf::from(winsafe::GetSystemDirectory().map_err(|_| io::Error::other(UNVERIFIED))?);
    let system_root = system
        .parent()
        .ok_or_else(|| io::Error::other(UNVERIFIED))?;
    let git = system_root
        .parent()
        .ok_or_else(|| io::Error::other(UNVERIFIED))?
        .join("Program Files/Git");
    for bin in ["mingw64/bin", "ucrt64/bin", "clangarm64/bin"] {
        let path = git.join(bin).join("git.exe");
        if path.is_file() {
            let mut command = Command::new(path);
            command
                .env_clear()
                .current_dir(&system)
                .env("SystemRoot", system_root);
            return Ok(command);
        }
    }
    Err(io::Error::other(UNVERIFIED))
}
