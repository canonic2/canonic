//! Branch name evidence for a host preparing a Git worktree.
//! Compare exact names. Local branch existence alone never authorizes reuse.

use std::collections::{BTreeMap, BTreeSet};

/// The result of checking a validated short branch name against local refs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Local<'a> {
    Absent,
    Present,
    /// A local branch that occupies a parent or child of this name.
    Blocked(&'a str),
}

fn nested(name: &str, parent: &str) -> bool {
    name.strip_prefix(parent)
        .is_some_and(|suffix| suffix.starts_with('/'))
}

/// Supply the complete full ref names, for example the lines from a
/// successful `git for-each-ref --format=%(refname) refs/heads/`. Check
/// output limits and validate the requested name in Git first. Never trim
/// Unicode whitespace. Only local branches share this namespace.
///
/// With several blocking children the first in input order is reported.
/// Repeat the check under the worktree lock before any write. Git still
/// decides whether a name can be created on the target filesystem.
#[must_use]
pub fn local<'a>(branch: &str, refs: impl IntoIterator<Item = &'a str>) -> Local<'a> {
    for name in refs {
        let Some(other) = name.strip_prefix("refs/heads/") else {
            continue;
        };
        if branch == other {
            return Local::Present;
        }
        if nested(branch, other) || nested(other, branch) {
            return Local::Blocked(other);
        }
    }
    Local::Absent
}

/// The authority for a short branch name in a picker.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Origin {
    Local,
    Remote,
}

/// Keep the whole record together, including any tracking, default, current
/// and worktree information supplied by the host.
pub struct Branch<T> {
    pub name: String,
    pub origin: Origin,
    pub metadata: T,
}

#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum PageError {
    #[error("branch page belongs to a different search or cursor")]
    Stale,
    #[error("branch page repeats a cursor")]
    Cycle,
}

/// Incremental results for one branch search. The caller bounds the number
/// and size of pages, owns transport, and chooses a fresh scope for each
/// search (e.g. environment, checkout, query and request generation).
pub struct Pages<S, T> {
    scope: S,
    rows: Vec<Branch<T>>,
    positions: BTreeMap<String, usize>,
    cursor: Option<String>,
    seen: BTreeSet<String>,
    finished: bool,
}

impl<S: Eq, T> Pages<S, T> {
    #[must_use]
    pub fn new(scope: S) -> Self {
        Self {
            scope,
            rows: Vec::new(),
            positions: BTreeMap::new(),
            cursor: None,
            seen: BTreeSet::new(),
            finished: false,
        }
    }

    /// Accept a reply for the current cursor (initially `None`). Pass the
    /// scope captured when sending the request. A missing next cursor ends
    /// the search. Rejected replies leave the rows and cursor untouched.
    ///
    /// Preserve first appearance order. Local entries win in either order,
    /// and the newest entry wins within one origin.
    ///
    /// # Errors
    ///
    /// Returns [`PageError::Stale`] after completion or for a mismatched
    /// scope or request, and [`PageError::Cycle`] for a repeated continuation.
    pub fn push(
        &mut self,
        scope: &S,
        request: Option<&str>,
        next: Option<String>,
        rows: impl IntoIterator<Item = Branch<T>>,
    ) -> Result<(), PageError> {
        if self.finished || self.scope != *scope || request != self.cursor.as_deref() {
            return Err(PageError::Stale);
        }
        if let Some(token) = &next
            && !self.seen.insert(token.clone())
        {
            return Err(PageError::Cycle);
        }
        for row in rows {
            if let Some(&index) = self.positions.get(&row.name) {
                if row.origin == Origin::Local || self.rows[index].origin == Origin::Remote {
                    self.rows[index] = row;
                }
            } else {
                self.positions.insert(row.name.clone(), self.rows.len());
                self.rows.push(row);
            }
        }
        self.finished = next.is_none();
        self.cursor = next;
        Ok(())
    }

    /// Continuation supplied by the last accepted page.
    #[must_use]
    pub fn cursor(&self) -> Option<&str> {
        self.cursor.as_deref()
    }

    #[must_use]
    pub fn finished(&self) -> bool {
        self.finished
    }

    #[must_use]
    pub fn rows(&self) -> &[Branch<T>] {
        &self.rows
    }
}
