//! Bounded current directory observations; never executes a shell builtin.
use crate::policy::Error;
use std::{
    cell::Cell,
    io::ErrorKind,
    path::{Component, Path, PathBuf},
};

pub(crate) struct Directories {
    observations: Cell<usize>,
}

impl Directories {
    pub(crate) fn new() -> Self {
        Self {
            observations: Cell::new(0),
        }
    }

    /// The physical directory `path` names. With `missing`, a path whose tail
    /// does not exist yet (an earlier command may create it) resolves through
    /// its nearest existing directory ancestor, as a write to a new file does.
    pub(crate) fn observe(
        &self,
        path: &Path,
        missing: bool,
        checkpoint: &dyn Fn() -> Result<(), Error>,
    ) -> Result<Option<String>, Error> {
        checkpoint()?;
        if !path.is_absolute() || path.as_os_str().len() > 4096 {
            return Ok(None);
        }
        let count = self.observations.get() + 1;
        if count > 128 {
            return Err(Error::Limit);
        }
        self.observations.set(count);
        let observed =
            resolve(path, missing).and_then(|path| path.into_os_string().into_string().ok());
        checkpoint()?;
        Ok(observed)
    }
}

/// Whether a shell can change to this existing folder: looking up `.` needs
/// the same search permission.
pub(crate) fn enterable(folder: &str) -> bool {
    std::fs::metadata(Path::new(folder).join(".")).is_ok()
}

/// Canonicalizes an existing directory, or resolves a missing tail through
/// its nearest existing ancestor when allowed. Refuses dangling symlinks,
/// unreadable or non-directory ancestors, and `..` below a missing component.
fn resolve(path: &Path, missing: bool) -> Option<PathBuf> {
    // A trailing separator makes the link checks below follow a dangling
    // link; inspect the final component itself.
    let normalized: PathBuf = path.components().collect();
    let mut ancestor = if missing { normalized.as_path() } else { path };
    let mut suffix = Vec::new();
    loop {
        match ancestor.canonicalize() {
            Ok(mut resolved) if resolved.is_dir() => {
                resolved.extend(suffix.into_iter().rev());
                return Some(resolved);
            }
            Err(error)
                if missing
                    && error.kind() == ErrorKind::NotFound
                    && ancestor
                        .symlink_metadata()
                        .is_err_and(|error| error.kind() == ErrorKind::NotFound) => {}
            _ => return None,
        }
        let Some(Component::Normal(name)) = ancestor.components().next_back() else {
            return None;
        };
        suffix.push(name);
        ancestor = ancestor.parent()?;
    }
}
