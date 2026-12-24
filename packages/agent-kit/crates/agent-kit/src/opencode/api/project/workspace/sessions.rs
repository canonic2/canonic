//! Recover the last workspace root and propose scoped session changes.
use super::{Error, Resolution, Status, absolute, directory, relative};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

pub(super) fn remember(mut location: Resolution, rows: &[Value]) -> Resolution {
    let candidate = rows
        .iter()
        .filter_map(|row| {
            let project = row["project_id"].as_str()?;
            if row["workspace_id"] != location.workspace
                || row["directory"] != location.input
                || project == location.id
                || project.is_empty()
                || project == "global"
                || project.starts_with("scratch-")
            {
                return None;
            }
            let rank = (row["time_updated"].as_u64()?, row["time_created"].as_u64()?);
            Some((rank, project, row["path"].as_str().unwrap_or_default()))
        })
        .max_by_key(|item| item.0);
    if let Some((_, project, path)) = candidate {
        let suffix = path.trim_start_matches('/');
        if !suffix.is_empty()
            && let Some(root) = location
                .input
                .strip_suffix(suffix)
                .and_then(|prefix| prefix.strip_suffix('/'))
            && absolute(root)
        {
            location.root = root.into();
        }
        location.id = project.into();
        location.status = Status::Remembered;
    }
    location
}

#[derive(PartialEq, Eq)]
struct Change {
    from: String,
    path: String,
}

/// Session link updates and possible directory retirements. The
/// project table itself remains under the application's control.
#[derive(PartialEq, Eq)]
pub struct Reconciliation {
    target: Resolution,
    changes: BTreeMap<String, Change>,
    unused: BTreeSet<String>,
}

fn field<'a>(row: &'a Value, key: &str) -> Result<&'a str, Error> {
    row[key]
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or(Error::Parameters)
}

impl Reconciliation {
    /// Supply a complete session link snapshot for the candidate
    /// directory IDs across workspaces, including global sessions.
    /// Only session ID, project ID, workspace ID and directory are read.
    ///
    /// # Errors
    /// Refuses missing IDs, ambiguous rows and unresolved locations.
    pub fn prepare(target: &Resolution, rows: &[Value]) -> Result<Self, Error> {
        if !matches!(target.status, Status::Git | Status::Remembered) {
            return Err(Error::Parameters);
        }
        let input = directory(&target.input);
        let root = directory(&target.root);
        let mut unused = BTreeSet::from([input.clone(), root.clone()]);
        unused.remove(&target.id);
        let mut changes = BTreeMap::new();
        let mut ids = BTreeSet::new();
        for row in rows {
            let id = field(row, "id")?;
            let from = field(row, "project_id")?;
            if !ids.insert(id) {
                return Err(Error::Parameters);
            }
            if from == target.id || (from != input && from != root && from != "global") {
                continue;
            }
            if target.id != input
                && row["workspace_id"] == target.workspace
                && let Some(path) = relative(&target.root, field(row, "directory")?)
            {
                changes.insert(
                    id.to_owned(),
                    Change {
                        from: from.into(),
                        path: path.into(),
                    },
                );
            } else {
                unused.remove(from);
            }
        }
        if target.id == input {
            unused.clear();
        }
        Ok(Self {
            target: target.clone(),
            changes,
            unused,
        })
    }

    #[must_use]
    pub fn target(&self) -> &Resolution {
        &self.target
    }

    /// Session ID, expected former project ID and new root-relative path.
    pub fn changes(&self) -> impl Iterator<Item = (&str, &str, &str)> {
        self.changes
            .iter()
            .map(|(id, row)| (id.as_str(), row.from.as_str(), row.path.as_str()))
    }

    /// Check again after all updates. Only archive a still-empty,
    /// non-VCS directory row. Never archive a global or local Git project.
    pub fn unused(&self) -> impl Iterator<Item = &str> {
        self.unused.iter().map(String::as_str)
    }

    /// Recheck binding, scope and permission in the host's transaction.
    /// Update only the project ID and relative path, preserving timestamps.
    ///
    /// # Errors
    /// A changed plan or refused review requires new approval.
    pub fn reviewed(
        self,
        target: &Resolution,
        rows: &[Value],
        approve: impl FnOnce(&Self) -> bool,
    ) -> Result<Self, Error> {
        if Self::prepare(target, rows)? != self || !approve(&self) {
            return Err(Error::Parameters);
        }
        Ok(self)
    }
}
