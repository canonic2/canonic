use super::{Check, Error};
use crate::opencode::approval::Target;
use std::path::{Component, Path, PathBuf};

/// Local server paths in the same canonical spelling. Supply the actor's
/// authorized location and only verified, registered roots of its project.
/// The selected session's base may be outside this scope.
pub struct Directories<'a> {
    pub location: &'a Path,
    pub home: Option<&'a Path>,
    pub worktrees: &'a [PathBuf],
}

fn clean(path: &Path) -> Result<PathBuf, Error> {
    if !path.is_absolute()
        || path
            .to_str()
            .is_none_or(|s| s.chars().any(char::is_control))
    {
        return Err(Error::Parameters);
    }
    let mut result = PathBuf::new();
    for component in path.components() {
        match component {
            Component::ParentDir => {
                result.pop();
            }
            Component::CurDir => {}
            other => result.push(other),
        }
    }
    Ok(result)
}

impl Directories<'_> {
    fn authorize(
        &self,
        path: &Path,
        approve: &mut impl FnMut(Check<'_>) -> bool,
    ) -> Result<(), Error> {
        let root = self
            .worktrees
            .iter()
            .find(|root| root.parent().is_some() && path.starts_with(root));
        let target = Target::directory(path, self.location, root.map(PathBuf::as_path))
            .map_err(|_| Error::Parameters)?;
        if target.external().is_some_and(|check| !approve(check)) {
            return Err(Error::Parameters);
        }
        Ok(())
    }

    /// Resolve a tool destination on the execution host. Require permission
    /// before looking up an external path, and reauthorize any different
    /// symlink destination before using it. Keep the final session action
    /// review separate. Recheck directory identity at mutation time.
    ///
    /// # Errors
    /// Refuses unapproved paths, missing directories and ambiguous names.
    pub fn resolve(
        &self,
        base: &Path,
        input: &str,
        approve: impl FnMut(Check<'_>) -> bool,
    ) -> Result<String, Error> {
        let path = self.resolve_with(base, input, approve, |path| {
            path.canonicalize().map_err(|_| Error::Parameters)
        })?;
        if !path.is_dir() {
            return Err(Error::Parameters);
        }
        path.into_os_string()
            .into_string()
            .map_err(|_| Error::Parameters)
    }

    /// Use a host filesystem snapshot with native path conventions. The
    /// callback returns an absolute canonical directory or fails. Never
    /// use client paths to authorize a remote server.
    ///
    /// # Errors
    /// Rejects ambiguous inputs, denied boundaries and failed lookups.
    pub fn resolve_with(
        &self,
        base: &Path,
        input: &str,
        mut approve: impl FnMut(Check<'_>) -> bool,
        lookup: impl FnOnce(&Path) -> Result<PathBuf, Error>,
    ) -> Result<PathBuf, Error> {
        let input = input.trim();
        if input.is_empty() || input.chars().any(char::is_control) || !base.is_absolute() {
            return Err(Error::Parameters);
        }
        let path = Path::new(input);
        let path = if let Ok(relative) = path.strip_prefix("~") {
            let home = self
                .home
                .filter(|p| p.is_absolute())
                .ok_or(Error::Parameters)?;
            home.join(relative)
        } else {
            base.join(path)
        };
        let requested = clean(&path)?;
        self.authorize(&requested, &mut approve)?;
        let canonical = lookup(&requested)?;
        if clean(&canonical)? != canonical {
            return Err(Error::Parameters);
        }
        if requested != canonical {
            self.authorize(&canonical, &mut approve)?;
        }
        Ok(canonical)
    }
}
