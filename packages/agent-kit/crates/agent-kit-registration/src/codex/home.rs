//! Codex configuration lookup and opt-in sharing between account folders.
use crate::{Error, Result, storage};
use std::{
    collections::BTreeMap,
    fs,
    path::{Component, Path, PathBuf},
    process::Command,
};

mod links;

/// Resolve the directory selected by the host's agent home overrides.
/// This is a lookup only. Validate overrides before opening any files.
#[must_use]
pub fn resolve(agent_homes: &BTreeMap<String, PathBuf>, home: &Path) -> PathBuf {
    agent_homes
        .get("codex")
        .cloned()
        .unwrap_or_else(|| home.join(".codex"))
}

/// One host-approved entry immediately under the shared home.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Share<'a> {
    /// Create this shared directory if it is missing.
    Directory(&'a str),
    /// Link an existing regular file. A missing file is a conflict.
    File(&'a str),
    /// Let Codex create its SQLite maintenance lock through the shared path.
    MaintenanceLock,
}

/// An optional set for hosts sharing native conversations. Review any
/// additional content (configuration, tools and plugins) separately.
pub const THREADS: &[Share<'static>] = &[
    Share::Directory("sessions"),
    Share::Directory("archived_sessions"),
    Share::Directory("shell_snapshots"),
    Share::Directory("thread-writer-locks"),
    Share::MaintenanceLock,
];

/// Two application-owned homes for a single trusted user. This is a
/// filesystem layout, not isolation from a process with access to both.
pub struct Overlay {
    shared: PathBuf,
    account: PathBuf,
}

fn conflict() -> Error {
    Error::Conflict("Codex account folder conflicts with the selected shared state".into())
}

fn check_root(path: &Path) -> Result<()> {
    if !path.is_absolute()
        || path.file_name().is_none()
        || path.components().any(|c| c == Component::ParentDir)
    {
        return Err(conflict());
    }
    storage::safe(path).map_err(|_| conflict())?;
    if path.try_exists()? && !path.is_dir() {
        return Err(conflict());
    }
    Ok(())
}

impl Overlay {
    /// Prepare the selected links without copying account data or replacing
    /// existing files. Use trusted absolute paths with no symlink ancestors.
    /// Serialize setup with all writers. Both folders and the selected
    /// content must belong to the same trust boundary.
    ///
    /// # Errors
    /// Rejects overlapping roots, unapproved links, conflicting entries,
    /// linked private files and unsupported link creation. If I/O fails,
    /// previously created directories and valid links can be reused on retry.
    pub fn prepare(shared: &Path, account: &Path, entries: &[Share<'_>]) -> Result<Self> {
        check_root(shared)?;
        check_root(account)?;
        let plan = links::selection(entries)?;
        if shared.starts_with(account) || account.starts_with(shared) {
            return Err(conflict());
        }
        for root in [shared, account] {
            storage::directory(root, true).map_err(|_| conflict())?;
        }
        let shared = fs::canonicalize(shared)?;
        let account = fs::canonicalize(account)?;
        if shared.starts_with(&account) || account.starts_with(&shared) {
            return Err(conflict());
        }
        let overlay = Self { shared, account };
        links::install(&overlay, &plan)?;
        Ok(overlay)
    }

    /// Use the shared root as the conversation namespace. Verify the
    /// selected account separately before permitting a continuation.
    #[must_use]
    pub fn shared(&self) -> &Path {
        &self.shared
    }

    /// Account-local home for credentials, model caches and private state.
    #[must_use]
    pub fn account(&self) -> &Path {
        &self.account
    }

    /// Select the account folder and open SQLite databases in place under
    /// the shared root. Apply any explicit host overrides afterwards. Codex
    /// configuration can independently select another database directory.
    pub fn configure(&self, command: &mut Command) {
        command
            .env("CODEX_HOME", &self.account)
            .env("CODEX_SQLITE_HOME", &self.shared);
    }

    /// Optional two-argument override for the bundled plugin marketplace.
    /// Supply before the host's own arguments. No shell quoting is needed.
    ///
    /// # Errors
    /// Rejects paths that cannot be expressed as a Unicode setting.
    pub fn marketplace_args(&self) -> Result<[String; 2]> {
        let path = self
            .account
            .join(".tmp/bundled-marketplaces/openai-bundled");
        let source = toml_edit::Value::from(path.to_str().ok_or_else(conflict)?);
        Ok([
            "-c".to_owned(),
            format!("marketplaces.openai-bundled.source={source}"),
        ])
    }
}
