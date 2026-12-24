//! Workspace catalogs, search and selective undo. The host supplies canonical
//! identities and immutable file versions (bytes, modes, or object-store IDs)
//! and performs the final atomic compare-and-swap under its own policy.
pub mod catalog;
pub mod menu;
pub mod search;
use crate::relay::{Result, error};
use std::collections::{BTreeMap, BTreeSet};

pub type Snapshot<V> = BTreeMap<String, V>;

/// A deletion has no replacement. A creation expects the path to be absent.
pub struct Change<'a, V> {
    pub path: &'a str,
    pub expected: Option<&'a V>,
    pub replacement: Option<&'a V>,
}

pub struct Changes<'a, V> {
    before: &'a Snapshot<V>,
    after: &'a Snapshot<V>,
}

impl<'a, V: Eq> Changes<'a, V> {
    #[must_use]
    pub fn between(before: &'a Snapshot<V>, after: &'a Snapshot<V>) -> Self {
        Self { before, after }
    }

    /// Created, changed and removed identities. Unchanged objects are omitted.
    pub fn paths(&self) -> impl Iterator<Item = &str> {
        self.before
            .keys()
            .chain(self.after.keys().filter(|p| !self.before.contains_key(*p)))
            .filter(|p| self.before.get(*p) != self.after.get(*p))
            .map(String::as_str)
    }

    /// Reverse selected changes only. Recheck every expectation inside the
    /// host transaction so a concurrent edit cannot be overwritten.
    ///
    /// # Errors
    /// A repeated, unrelated or drifted path refuses the entire batch.
    pub fn restore(
        &self,
        selected: &[&str],
        current: &Snapshot<V>,
        commit: impl FnOnce(&[Change<'_, V>]) -> Result<()>,
    ) -> Result<()> {
        let mut batch = Vec::new();
        let mut seen = BTreeSet::new();
        for &path in selected {
            let expected = self.after.get(path);
            let replacement = self.before.get(path);
            if !seen.insert(path) || expected == replacement || expected != current.get(path) {
                return Err(error(
                    "workspace_conflict",
                    "Selected workspace state has changed",
                ));
            }
            batch.push(Change {
                path,
                expected,
                replacement,
            });
        }
        if batch.is_empty() {
            return Ok(());
        }
        commit(&batch)
    }
}
