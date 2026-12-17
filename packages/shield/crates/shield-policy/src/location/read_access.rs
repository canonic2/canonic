//! The one read rule every Shield read check applies: inside a read root the
//! developer approved, a path is readable unless the developer denied it.
//! Approved roots are the project, its `access_paths` folders and verified Hub
//! sibling checkouts, as [`Observer::readable_roots`] defines them. Fixed
//! protections apply only outside them. Temporary and session-output folders
//! Shield grants agents on its own keep their separate, narrower scope.

use std::cell::OnceCell;
use std::path::{Path, PathBuf};

use super::{Observer, native_path_within as within};
use crate::configuration::AccessPaths;

/// The approved read roots and explicit read denials for one request. A
/// denial wins over every root; a path in no root is left to other checks.
pub struct ReadAccess<'a> {
    project: &'a Path,
    cwd: &'a Path,
    paths: AccessPaths,
    denied: Vec<(PathBuf, PathBuf)>,
    // Resolved on first use: most reads stay inside the project and never
    // need the configured or managed roots observed.
    roots: OnceCell<Vec<PathBuf>>,
}

impl<'a> ReadAccess<'a> {
    #[must_use]
    pub fn new(project: &'a Path, cwd: &'a Path, paths: AccessPaths) -> Self {
        let denied = paths
            .deny_read
            .iter()
            .map(|entry| {
                let declared = project.join(AccessPaths::exclusion_name(entry));
                let resolved = resolve_existing(&declared);
                (declared, resolved)
            })
            .collect();
        Self {
            project,
            cwd,
            paths,
            denied,
            roots: OnceCell::new(),
        }
    }

    /// Whether any `deny_read` entry exists.
    #[must_use]
    pub fn denies_any(&self) -> bool {
        !self.denied.is_empty()
    }

    /// The first `deny_read` entry, for reads whose footprint is unknown.
    #[must_use]
    pub fn first_denied(&self) -> Option<&str> {
        self.paths.deny_read.first().map(String::as_str)
    }

    /// The `deny_read` entry covering `path`, or, with `descendants`, one
    /// inside it.
    #[must_use]
    pub fn denied(&self, path: &Path, descendants: bool) -> Option<&str> {
        self.denied
            .iter()
            .zip(&self.paths.deny_read)
            .find_map(|((declared, resolved), entry)| {
                [declared, resolved]
                    .iter()
                    .any(|excluded| {
                        within(path, excluded) || (descendants && within(excluded, path))
                    })
                    .then_some(entry.as_str())
            })
    }

    /// Whether `path`, or the path an absolute alias resolves to, is inside
    /// an approved read root. A relative path names a file in some other
    /// folder and is never inside one.
    #[must_use]
    pub fn approved(&self, path: &Path) -> bool {
        let resolved = path.is_absolute().then(|| resolve_existing(path));
        let inside = |root: &Path| {
            within(path, root) || resolved.as_deref().is_some_and(|p| within(p, root))
        };
        inside(self.project) || self.roots().iter().any(|root| inside(root))
    }

    fn roots(&self) -> &[PathBuf] {
        self.roots.get_or_init(|| {
            Observer::readable_roots(self.project, self.cwd, &self.paths).unwrap_or_default()
        })
    }
}

/// `path` with its longest existing ancestor canonicalized and the missing
/// remainder appended, or `path` unchanged when no ancestor resolves. A new
/// file below a symlink still targets the symlink's directory; resolve before
/// lexical cleanup to preserve `link/..` semantics.
#[must_use]
pub fn resolve_existing(path: &Path) -> PathBuf {
    let mut ancestor = path;
    let mut suffix = Vec::new();
    loop {
        if let Ok(mut resolved) = ancestor.canonicalize() {
            for part in suffix.iter().rev() {
                resolved.push(part);
            }
            return resolved;
        }
        let Some(name) = ancestor.file_name() else {
            return path.to_path_buf();
        };
        suffix.push(name);
        let Some(parent) = ancestor.parent() else {
            return path.to_path_buf();
        };
        ancestor = parent;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn access_paths(value: serde_json::Value) -> AccessPaths {
        serde_json::from_value(value).unwrap()
    }

    #[test]
    fn every_approved_read_root_reads_everything_it_holds_unless_denied() {
        let fixture = assert_fs::TempDir::new().unwrap();
        let parent = fixture.path().canonicalize().unwrap();
        let project = parent.join("project");
        let sibling = parent.join("sibling");
        let writable = parent.join("writable");
        let outside = parent.join("outside");
        for folder in [&project, &sibling, &writable, &outside] {
            std::fs::create_dir_all(folder.join(".shield/state")).unwrap();
        }
        let paths = access_paths(serde_json::json!({
            "read": [sibling],
            "write": [writable],
            "deny_read": [sibling.join(".shield/state/private"), "secret"],
        }));
        let access = ReadAccess::new(&project, &project, paths);
        for allowed in [
            project.join(".shield/state/history.json"),
            sibling.join(".shield/state/history.json"),
            writable.join(".shield/state/history.json"),
        ] {
            assert!(access.approved(&allowed), "{allowed:?}");
            assert_eq!(access.denied(&allowed, false), None, "{allowed:?}");
        }
        let private = sibling.join(".shield/state/private");
        assert_eq!(access.denied(&private.join("key"), false), private.to_str());
        assert_eq!(
            access.denied(&project.join("secret/file"), false),
            Some("secret")
        );
        // A recursive read above a denial reaches it.
        assert_eq!(access.denied(&sibling, false), None);
        assert_eq!(access.denied(&sibling, true), private.to_str());
        assert!(!access.approved(&outside.join(".shield/state/history.json")));
        assert!(!access.approved(Path::new("sibling/file")));
    }

    #[test]
    fn project_reads_never_observe_the_other_roots() {
        let fixture = assert_fs::TempDir::new().unwrap();
        let project = fixture.path().canonicalize().unwrap();
        let paths = access_paths(serde_json::json!({"read": ["/acme-missing-root"]}));
        let access = ReadAccess::new(&project, &project, paths);
        assert!(access.approved(&project.join("file")));
        assert!(access.roots.get().is_none());
    }
}
