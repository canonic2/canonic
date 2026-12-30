//! Follow an approved lexical read without walking a link target's parents.
use super::{Document, Invalid, Reader, Roots, Source, Target, checked};
use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
};

/// A host that supports local link resolution in its approved namespace.
pub trait Local: Reader {
    /// Return a consistent absolute path for identity comparison. Handle
    /// missing prior files using the nearest existing ancestor. Reauthorize
    /// each access, including links, within the same filesystem snapshot.
    ///
    /// # Errors
    /// Reject denied paths, cycles and uncertain identities.
    fn resolve(&mut self, path: &Path) -> Result<PathBuf, Invalid>;
}

fn identity(reader: &mut impl Local, path: &Path) -> Result<PathBuf, Invalid> {
    checked(path)?;
    let resolved = reader.resolve(path)?;
    checked(&resolved)?;
    Ok(resolved)
}

impl Roots<'_> {
    /// Discover nearby instructions after an approved local read. Provide
    /// the original absolute paths for the roots, working directory and
    /// target. Supply visible local files from this environment only.
    /// Serialize discovery through publication with the session history.
    ///
    /// # Errors
    /// Reject targets outside the declared roots, invalid paths, resolution
    /// failures and the same policy or budget failures as [`Self::after_read`].
    pub fn nearby(
        &self,
        cwd: &Path,
        target: Target<'_>,
        names: &[&str],
        visible: &BTreeSet<Source>,
        reader: &mut impl Local,
    ) -> Result<Vec<Document>, Invalid> {
        self.validate()?;
        checked(cwd)?;
        let (Target::File(path) | Target::Directory(path)) = target;
        checked(path)?;
        let base = [cwd, self.workspace, self.project]
            .into_iter()
            .filter(|dir| path.starts_with(dir))
            .max_by_key(|dir| dir.components().count())
            .ok_or(Invalid)?;
        let working = identity(reader, cwd)?;
        let location = identity(reader, self.workspace)?;
        let root = if base == cwd {
            working.as_path()
        } else if base == self.workspace {
            location.as_path()
        } else {
            &identity(reader, base)?
        };
        // Resolve the anchor only. Keep every component below it lexical.
        let mapped = root.join(path.strip_prefix(base).map_err(|_| Invalid)?);
        let target = match target {
            Target::File(_) => Target::File(&mapped),
            Target::Directory(_) => Target::Directory(&mapped),
        };
        let scope = Roots {
            workspace: root,
            project: root,
            home: None,
            global: None,
        };
        let boundary = |dir: &Path| working.starts_with(dir) || location.starts_with(dir);
        let found = scope.discover(target, names, visible, 512 * 1024, reader, |dir, host| {
            Ok(boundary(dir) || boundary(&identity(host, dir)?))
        })?;
        if found.is_empty() {
            return Ok(found);
        }

        let mut seen = BTreeSet::new();
        for source in visible {
            if let Source::File(file) = source {
                seen.insert(identity(reader, file)?);
            }
        }
        let mut unique = Vec::new();
        for doc in found {
            if let Source::File(file) = &doc.source
                && seen.insert(identity(reader, file)?)
            {
                unique.push(doc);
            }
        }
        Ok(unique)
    }
}
