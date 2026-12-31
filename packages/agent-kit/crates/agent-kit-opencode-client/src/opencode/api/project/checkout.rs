//! Project-bound SDK and HTTP checkout plans. All paths use the server's
//! filesystem. Require its canonical spellings when checking receipts.
use super::{Error, Value, field, json};
use std::collections::BTreeSet;

/// Bind operations to a project reviewed on one server. Keep the account,
/// project settings, setup script and filesystem identity under review.
pub struct Worktrees<'a> {
    id: &'a str,
    root: &'a str,
}

/// The exact creation request and the scope of the expected reply.
pub struct Creation<'a> {
    root: &'a str,
    body: Value,
}

impl<'a> Worktrees<'a> {
    /// Use the project from a trusted location or project listing.
    ///
    /// # Errors
    /// Rejects missing identifiers or canonical directories.
    pub fn bind(project: &'a Value) -> Result<Self, Error> {
        Ok(Self {
            id: field(project, "id")?,
            root: field(project, "canonical")?,
        })
    }

    /// Fields for `worktree.list` or an approved `worktree.refresh`.
    #[must_use]
    pub fn key(&self) -> Value {
        json!({"projectID":self.id})
    }

    /// Bind approved options for `worktree.create`. The directory is a
    /// parent. A name, if provided, selects one child under that parent.
    ///
    /// # Errors
    /// Refuses a second project ID, an unsafe name, a malformed field or
    /// explicit use of the canonical working directory as a parent.
    pub fn create(&self, mut options: Value) -> Result<Creation<'a>, Error> {
        let fields = options.as_object().ok_or(Error::Parameters)?;
        for (key, value) in fields {
            let s = value
                .as_str()
                .filter(|v| !v.trim().is_empty() && !v.contains('\0'))
                .ok_or(Error::Parameters)?;
            let accepted = match key.as_str() {
                "name" => component(s),
                "directory" => base(s) != base(self.root),
                "branch" | "from" => true,
                _ => false,
            };
            if !accepted {
                return Err(Error::Parameters);
            }
        }
        options["projectID"] = self.id.into();
        Ok(Creation {
            root: self.root,
            body: options,
        })
    }

    /// Bind an approved removal to a matching entry in a fresh inventory
    /// of this project. Check server-side path identity, activity and
    /// uncommitted changes separately before dispatching `worktree.remove`.
    ///
    /// # Errors
    /// Refuses ambiguous, stale, canonical and strategy-less entries.
    pub fn remove(&self, reviewed: &Value, latest: &[Value], force: bool) -> Result<Value, Error> {
        check_rows(latest)?;
        if !latest.contains(reviewed) {
            return Err(Error::Response);
        }
        self.removal(reviewed, force)
    }

    pub(super) fn removal(&self, entry: &Value, force: bool) -> Result<Value, Error> {
        let dir = field(entry, "directory")?;
        if base(dir) == base(self.root)
            || entry["strategy"]
                .as_str()
                .is_none_or(|s| s.trim().is_empty())
        {
            return Err(Error::Parameters);
        }
        Ok(json!({"projectID":self.id,"directory":dir,"force":force}))
    }
}

pub(super) fn check_rows(rows: &[Value]) -> Result<(), Error> {
    let mut seen = BTreeSet::new();
    for row in rows {
        if !seen.insert(base(field(row, "directory")?))
            || row.get("strategy").is_some_and(|v| !v.is_string())
        {
            return Err(Error::Response);
        }
    }
    Ok(())
}

fn component(name: &str) -> bool {
    !matches!(name, "" | "." | "..") && !name.contains(['/', '\\', '\0'])
}

fn base(path: &str) -> &str {
    path.trim_end_matches(['/', '\\'])
}

impl Creation<'_> {
    /// Inspect and dispatch once. A lost reply requires a fresh inventory.
    #[must_use]
    pub fn input(&self) -> &Value {
        &self.body
    }

    /// Check the unwrapped receipt. For an explicit parent, require
    /// one direct child and permit the server's collision suffixes.
    /// A custom strategy or a server-selected parent can require additional
    /// path review. A receipt never authorizes filesystem access.
    ///
    /// # Errors
    /// Refuses root reuse, a different parent or an unexpected child.
    pub fn confirm(self, info: &Value) -> Result<String, Error> {
        let actual = field(info, "directory")?;
        if base(actual) == base(self.root) {
            return Err(Error::Response);
        }
        if let Some(parent) = self.body["directory"].as_str() {
            let separator = if parent.contains('\\') { '\\' } else { '/' };
            let (dir, leaf) = actual.rsplit_once(separator).ok_or(Error::Response)?;
            if dir != base(parent) || !component(leaf) {
                return Err(Error::Response);
            }
            if let Some(name) = self.body["name"].as_str()
                && leaf != name
                && !(2..=10).any(|i| leaf == format!("{name}-{i}"))
            {
                return Err(Error::Response);
            }
        }
        Ok(actual.to_owned())
    }
}
