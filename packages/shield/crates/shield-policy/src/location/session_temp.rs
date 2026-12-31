//! Request-scoped working-root and verified session-temporary root helpers.
use super::{Observer, ReferenceRoot};
use std::path::{Component, Path, PathBuf};

impl Observer {
    /// Verify one request-scoped working root and resolve `suffix` beneath it.
    /// `creatable` permits roots that do not yet exist (skills and session scratch).
    pub(super) fn working_root(
        &self,
        root: &Path,
        suffix: &str,
        follow: bool,
        creatable: bool,
    ) -> Option<ReferenceRoot> {
        let base = self.observed(root, true)?;
        let path = self.observed(&root.join(suffix), follow)?;
        let directory = creatable && self.present(&base) == Ok(false) || self.directory(&base)?;
        if base != *root || !directory || !path.starts_with(root) {
            self.unverified.set(true);
            return None;
        }
        Some(path.into())
    }

    /// Resolve all verified session-owned temporary roots for `root: session_temp`.
    /// Missing or empty observations mark the observer unverified and return `None`.
    pub(super) fn verified_session_temp_roots(
        &self,
        suffix: &str,
        follow: bool,
    ) -> Option<Vec<ReferenceRoot>> {
        let Some(scope) = self
            .working_files
            .as_ref()
            .filter(|scope| !scope.session_temp.is_empty())
        else {
            self.unverified.set(true);
            return None;
        };
        scope
            .session_temp
            .iter()
            .map(|root| self.working_root(root, suffix, follow, true))
            .collect()
    }

    /// Match `path` against verified session-owned temporary roots for
    /// `accept: verified_session_temp`. Returns `Ok(None)` when working files
    /// were observed with no session-temp roots, and `Err(())` when no working
    /// files were observed or a session-temp root fails verification.
    pub(super) fn accepted_session_root(&self, path: &Path) -> Result<Option<PathBuf>, ()> {
        let Some(scope) = &self.working_files else {
            self.unverified.set(true);
            return Err(());
        };
        if scope.session_temp.is_empty() {
            return Ok(None);
        }
        let roots = self.verified_session_temp_roots(".", true).ok_or(())?;
        Ok(roots
            .into_iter()
            .find(|root| root.relative(path).is_some())
            .map(|root| root.path))
    }

    /// Whether `path` lies inside, equals, or (when `recursive`) reaches `excluded`.
    pub(super) fn held_by(
        &self,
        path: &Path,
        excluded: &Path,
        recursive: bool,
    ) -> Result<bool, ()> {
        let Some(resolved) = self.observed(excluded, true) else {
            return Err(());
        };
        let reached = recursive && (excluded.starts_with(path) || resolved.starts_with(path));
        Ok(path.starts_with(excluded)
            || path.starts_with(&resolved)
            || reached
            || self.same_entry(path, &resolved)?)
    }

    /// Whether `path` inside a verified session-temp root reaches a protected
    /// entry (`.shield`, `.config/shield`, an explicit policy file, or a
    /// request-protected folder that does not enclose the session root itself).
    pub(super) fn session_temp_protected(&self, path: &Path, recursive: bool) -> Result<bool, ()> {
        let Some(base_root) = self.working_files.as_ref().and_then(|scope| {
            scope
                .session_temp
                .iter()
                .find(|root| path.starts_with(root))
                .map(PathBuf::as_path)
        }) else {
            return Ok(false);
        };
        if let Ok(relative) = path.strip_prefix(base_root) {
            let parts: Vec<_> = relative.components().map(Component::as_os_str).collect();
            if crate::layout::bundle_index(&parts).is_some() {
                return Ok(true);
            }
        }
        let bundle_roots =
            std::iter::once(base_root).chain((recursive && path != base_root).then_some(path));
        for dir in bundle_roots {
            for bundle in [crate::layout::SHIELD, crate::layout::GROUPED_BUNDLE] {
                let candidate = dir.join(bundle);
                let Some(resolved) = self.observed(&candidate, true) else {
                    return Err(());
                };
                let exists = match self.present(&resolved) {
                    Ok(true) => true,
                    Ok(false) => std::fs::symlink_metadata(&candidate)
                        .is_ok_and(|m| m.file_type().is_symlink()),
                    Err(()) => return Err(()),
                };
                if exists && self.held_by(path, &candidate, recursive)? {
                    return Ok(true);
                }
            }
        }
        for excluded in crate::layout::explicit_policy_files() {
            if self.held_by(path, &excluded, recursive)? {
                return Ok(true);
            }
        }
        for excluded in self.working_files.iter().flat_map(|scope| &scope.protected) {
            // An agent config home enclosing its own verified scratch folder is
            // carved out by the adapter; sibling entries already fail containment.
            let Some(resolved) = self.observed(excluded, true) else {
                return Err(());
            };
            if base_root.starts_with(excluded) || base_root.starts_with(&resolved) {
                continue;
            }
            if self.held_by(path, excluded, recursive)? {
                return Ok(true);
            }
        }
        Ok(false)
    }
}
