//! Claude Code's user state file (`.claude.json`): bounded reads, recorded MCP
//! server rejections, and per-folder records edited under Claude Code's own
//! lock.
//!
//! Claude Code keeps one record per folder under `projects`, keyed by the
//! folder's path. Its trust dialog saves `hasTrustDialogAccepted: true` there,
//! and it saves per-folder history and decisions beside it. This module edits
//! only the selected record and keeps every other byte of the file.
#[cfg(feature = "relay")]
pub mod context;
#[cfg(feature = "relay")]
pub mod fork;
#[cfg(feature = "relay")]
pub mod goals;
pub mod launcher;
#[cfg(feature = "relay")]
pub mod mcp;
#[cfg(feature = "relay")]
pub mod models;
#[cfg(feature = "relay")]
pub mod rewind;
pub mod session;
#[cfg(feature = "relay")]
pub mod steering;
#[cfg(feature = "relay")]
pub mod tasks;
#[cfg(all(feature = "control", unix))]
pub mod transcript;
#[cfg(unix)]
pub mod workspace;

use crate::{Error, Format, Result, document, storage};
use serde_json::{Map, Value};
use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

/// The state file's name inside a [`Profile`] folder.
pub const STATE_FILE: &str = ".claude.json";
/// The folder lock Claude Code takes before it saves [`STATE_FILE`].
pub const STATE_LOCK: &str = ".claude.json.lock";
/// Largest state file read or written. Claude Code keeps per-folder history in
/// it, so a long-used profile outgrows the setup bound, [`storage::LIMIT`].
pub const STATE_LIMIT: u64 = 32 * 1024 * 1024;
/// How long Claude Code's lock may go unrefreshed before Claude takes it over.
const LOCK_STALE: Duration = Duration::from_secs(10);
/// Past the stale window, so an abandoned lock is always taken over in time.
const LOCK_WAIT: Duration = Duration::from_secs(12);
const PROJECTS: &str = "projects";
const TRUST: &str = "hasTrustDialogAccepted";

/// Claude Code's resolved user configuration directory, distinguishing the
/// default home profile (`~/.claude.json` + `~/.claude/settings.json`) from an
/// explicit `CLAUDE_CONFIG_DIR` override where both files live directly in the
/// override folder.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UserConfigDir {
    Home(PathBuf),
    Override(PathBuf),
}

impl UserConfigDir {
    /// Resolve Claude Code's user configuration directory from an explicit
    /// `CLAUDE_CONFIG_DIR` override or `home`.
    ///
    /// # Errors
    /// Returns an error if `override_dir` is empty or relative.
    pub fn resolve(home: &Path, override_dir: Option<&Path>) -> Result<Self> {
        match override_dir {
            Some(directory) => {
                if !directory.is_absolute() {
                    return Err(Error::invalid("CLAUDE_CONFIG_DIR must be absolute"));
                }
                Ok(Self::Override(directory.to_path_buf()))
            }
            None => Ok(Self::Home(home.to_path_buf())),
        }
    }

    /// Resolve from the process `CLAUDE_CONFIG_DIR` environment variable when
    /// set and absolute, falling back to `home`.
    #[must_use]
    pub fn from_env_or_home(home: PathBuf) -> Self {
        if let Some(directory) = std::env::var_os("CLAUDE_CONFIG_DIR")
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
        {
            return Self::Override(directory);
        }
        Self::Home(home)
    }

    /// Folder holding `settings.json`: `$CLAUDE_CONFIG_DIR` or `$HOME/.claude`.
    #[must_use]
    pub fn settings_dir(&self) -> PathBuf {
        match self {
            Self::Home(home) => home.join(".claude"),
            Self::Override(directory) => directory.clone(),
        }
    }

    /// Folder holding `.claude.json`: `$CLAUDE_CONFIG_DIR` or `$HOME`.
    #[must_use]
    pub fn state_dir(&self) -> &Path {
        match self {
            Self::Home(directory) | Self::Override(directory) => directory,
        }
    }
}

/// The folder holding a Claude Code profile's [`STATE_FILE`]: the home folder
/// for the default profile, or the folder an absolute `CLAUDE_CONFIG_DIR`
/// names. The folder itself may be reached through a link; the state file may
/// not be one.
#[derive(Clone, Debug)]
pub struct Profile {
    directory: PathBuf,
}

impl Profile {
    #[must_use]
    pub fn new(directory: impl Into<PathBuf>) -> Self {
        Self {
            directory: directory.into(),
        }
    }

    /// The profile's state file.
    #[must_use]
    pub fn state_file(&self) -> PathBuf {
        self.directory.join(STATE_FILE)
    }

    /// The lock folder Claude Code creates while it saves the state file.
    #[must_use]
    pub fn state_lock(&self) -> PathBuf {
        self.directory.join(STATE_LOCK)
    }

    /// Read the state file, or `None` when the profile has none, as before
    /// Claude Code's first sign-in.
    ///
    /// # Errors
    /// Returns an error for a linked, special or oversized state file, a file
    /// that is not one JSON object, or a filesystem failure.
    pub fn read(&self) -> Result<Option<State>> {
        let Some(directory) = self.resolved()? else {
            return Ok(None);
        };
        read_state(&directory.join(STATE_FILE))
    }

    /// Record Claude Code's trust for `folder`, the record its own trust
    /// dialog saves, keeping every other field and the file's permissions.
    /// Returns whether the file changed. Nothing is written, and the lock is
    /// not taken, when `seen` (the state as the caller read it) already has
    /// the record.
    ///
    /// # Errors
    /// Returns an error when the profile has no state file, Claude Code holds
    /// its lock past the wait, the folder's record is malformed, the result
    /// would exceed [`STATE_LIMIT`], or reading or replacing the file fails.
    pub fn record_trust(&self, seen: &State, folder: &str) -> Result<bool> {
        if seen.trusted(folder)? {
            return Ok(false);
        }
        self.edit(|state| {
            let state = state.ok_or_else(|| missing(self))?;
            if state.trusted(folder)? {
                return Ok(None);
            }
            let (_, edited) = document::edit_path(
                &state.source,
                Format::Json,
                &[PROJECTS, folder],
                TRUST,
                Some(&Value::Bool(true)),
            )?;
            Ok(Some(edited))
        })
    }

    /// Remove the record Claude Code keeps for `folder`, such as one for a
    /// checkout that was deleted. Records for every other folder, including
    /// its parents, stay. Returns whether a record was removed; a profile
    /// without a state file or a record for the folder is left alone.
    ///
    /// # Errors
    /// Returns an error when Claude Code holds its lock past the wait, the
    /// profile's records are malformed, or reading or replacing the file fails.
    pub fn forget_folder(&self, folder: &str) -> Result<bool> {
        match self.read()? {
            Some(state) if state.folder(folder)?.is_some() => {}
            _ => return Ok(false),
        }
        // The file may go between that read and the one under the lock; a
        // profile without it has no record to remove.
        self.edit(|state| {
            let Some(state) = state else {
                return Ok(None);
            };
            if state.folder(folder)?.is_none() {
                return Ok(None);
            }
            let (_, edited) = document::edit(&state.source, Format::Json, PROJECTS, folder, None)?;
            Ok(Some(edited))
        })
    }

    /// Read the state again under Claude Code's lock, since a running Claude
    /// Code may have saved since the caller read it, and replace the file with
    /// `change`'s result in one rename. `change` sees `None` when the profile
    /// has no state file; `None` from it leaves the file alone.
    fn edit(&self, change: impl FnOnce(Option<&State>) -> Result<Option<String>>) -> Result<bool> {
        // Resolve the folder once, so the lock and the file it guards are in
        // the same folder even if a link to it changes meanwhile.
        let Some(directory) = self.resolved()? else {
            return change(None).map(|_| false);
        };
        let _lock = StateLock::acquire(&directory.join(STATE_LOCK), LOCK_WAIT)?;
        let path = directory.join(STATE_FILE);
        let Some(edited) = change(read_state(&path)?.as_ref())? else {
            return Ok(false);
        };
        storage::stage_bounded(&path, edited.as_bytes(), false, STATE_LIMIT)
            .map_err(|error| {
                Error::invalid(format!(
                    "Could not update Claude Code's state in {}: {error}",
                    path.display()
                ))
            })?
            .publish()?;
        Ok(true)
    }

    /// The profile folder's resolved path, so a linked folder is followed
    /// while a linked state file is still refused. `None` when the folder does
    /// not exist.
    fn resolved(&self) -> Result<Option<PathBuf>> {
        match self.directory.canonicalize() {
            Ok(directory) => Ok(Some(directory)),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error.into()),
        }
    }
}

fn read_state(path: &Path) -> Result<Option<State>> {
    storage::read_bounded(path, STATE_LIMIT)?
        .map(|(bytes, _)| State::parse(bytes))
        .transpose()
}

fn missing(profile: &Profile) -> Error {
    Error::invalid(format!(
        "Claude Code profile has no {STATE_FILE} in {}",
        profile.directory.display()
    ))
}

/// Claude Code's state as read from its file: one JSON object.
#[derive(Clone, Debug)]
pub struct State {
    source: String,
    root: Map<String, Value>,
}

impl State {
    /// Parse a state file's bytes.
    ///
    /// # Errors
    /// Returns an error for invalid UTF-8 or a document that is not one JSON
    /// object.
    pub fn parse(bytes: Vec<u8>) -> Result<Self> {
        let malformed = || Error::invalid("Malformed Claude Code state");
        let source = String::from_utf8(bytes).map_err(|_| malformed())?;
        let Value::Object(root) = serde_json::from_str(&source).map_err(|_| malformed())? else {
            return Err(malformed());
        };
        Ok(Self { source, root })
    }

    /// The record for the folder `key`, which must be an object.
    ///
    /// # Errors
    /// Returns an error when `projects` or the folder's record is not an object.
    pub fn folder(&self, key: &str) -> Result<Option<&Map<String, Value>>> {
        let Some(projects) = self.root.get(PROJECTS) else {
            return Ok(None);
        };
        let projects = projects
            .as_object()
            .ok_or_else(|| Error::invalid("Malformed Claude project decisions"))?;
        projects
            .get(key)
            .map(|record| {
                record
                    .as_object()
                    .ok_or_else(|| Error::invalid("Malformed Claude project decision"))
            })
            .transpose()
    }

    /// Whether the folder `key` has its own trust record. A trusted parent
    /// folder does not count.
    ///
    /// # Errors
    /// Returns an error as [`Self::folder`] does.
    pub fn trusted(&self, key: &str) -> Result<bool> {
        Ok(self
            .folder(key)?
            .is_some_and(|record| record.get(TRUST) == Some(&Value::Bool(true))))
    }

    /// The MCP servers the profile rejects overall or for any of `folders`,
    /// whatever each folder's trust.
    ///
    /// # Errors
    /// Returns an error for a malformed record or rejection list.
    pub fn rejected_mcp_servers(&self, folders: &[&str]) -> Result<BTreeSet<String>> {
        let mut rejected = BTreeSet::new();
        collect_rejected_mcp_servers(&self.root, &mut rejected)?;
        for folder in folders {
            if let Some(record) = self.folder(folder)? {
                collect_rejected_mcp_servers(record, &mut rejected)?;
            }
        }
        Ok(rejected)
    }
}

/// Add the MCP servers a Claude Code settings object rejects
/// (`disabledMcpjsonServers` and `disabledMcpServers`) to `rejected`. Applies
/// to the state file's records and to Claude's `settings.json` files alike.
///
/// # Errors
/// Returns an error when either list is not a list of strings.
pub fn collect_rejected_mcp_servers(
    settings: &Map<String, Value>,
    rejected: &mut BTreeSet<String>,
) -> Result<()> {
    let malformed = || Error::invalid("Malformed Claude MCP rejection list");
    for key in ["disabledMcpjsonServers", "disabledMcpServers"] {
        let Some(aliases) = settings.get(key) else {
            continue;
        };
        for alias in aliases.as_array().ok_or_else(malformed)? {
            rejected.insert(alias.as_str().ok_or_else(malformed)?.into());
        }
    }
    Ok(())
}

/// Claude Code's own lock on its state file: a folder, created atomically,
/// that every Claude Code process takes before it saves the file.
struct StateLock(PathBuf);

impl StateLock {
    /// Take the lock, waiting up to `wait` for the holder to finish.
    ///
    /// Claude Code refreshes its lock while it holds it, and takes over one
    /// left unrefreshed for `LOCK_STALE`, as from a process that was killed.
    /// This does the same, so an abandoned lock never blocks every later edit.
    fn acquire(path: &Path, wait: Duration) -> Result<Self> {
        let deadline = Instant::now() + wait;
        loop {
            match std::fs::create_dir(path) {
                Ok(()) => return Ok(Self(path.to_owned())),
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                    let stale = std::fs::symlink_metadata(path)
                        .and_then(|lock| lock.modified())
                        .is_ok_and(|refreshed| {
                            refreshed.elapsed().is_ok_and(|age| age > LOCK_STALE)
                        });
                    // Retry at once only after a takeover. Whatever remove_dir
                    // can't remove (a file, a link, a folder with contents) is
                    // waited out like a live lock; retrying it at once would
                    // spin forever without reaching the deadline.
                    if stale
                        && std::fs::remove_dir(path).map_or_else(
                            |error| error.kind() == std::io::ErrorKind::NotFound,
                            |()| true,
                        )
                    {
                        continue;
                    }
                    if Instant::now() >= deadline {
                        return Err(Error::Conflict(format!(
                            "Claude Code is saving your profile and holds {}. Retry once it has saved",
                            path.display()
                        )));
                    }
                    std::thread::sleep(Duration::from_millis(50));
                }
                Err(error) => {
                    return Err(Error::invalid(format!(
                        "Could not lock your Claude Code profile at {}: {error}",
                        path.display()
                    )));
                }
            }
        }
    }
}

impl Drop for StateLock {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir(&self.0);
    }
}

#[cfg(test)]
mod tests;
