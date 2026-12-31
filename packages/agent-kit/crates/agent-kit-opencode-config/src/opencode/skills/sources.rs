//! Plan skill sources separately from authorizing and reading them.
use super::Invalid;
use crate::opencode::config::Settings;
use std::{
    collections::BTreeSet,
    path::{Component, Path, PathBuf},
};
use url::Url;

/// An ordered discovery candidate. Recheck paths and origins before use.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum Location {
    Directory(PathBuf),
    Catalog(Url),
}

/// Resolve singular and plural directories from low to high priority,
/// followed by configured paths and HTTP catalogs in settings order.
/// Supply only admitted configuration directories. Resolve relative
/// entries against the workspace. No access or fetch is performed.
///
/// # Errors
/// Refuses malformed settings, unknown home expansion, unsafe paths,
/// credentials, queries and fragments.
pub fn configured(
    settings: &Settings,
    directories: &[PathBuf],
    workspace: &Path,
    home: Option<&Path>,
) -> Result<Vec<Location>, Invalid> {
    let mut ordered = Vec::new();
    let mut seen = BTreeSet::new();
    let mut add = |location: Location| -> Result<(), Invalid> {
        if let Location::Directory(path) = &location
            && (!path.is_absolute()
                || path.components().any(|c| c == Component::ParentDir)
                || path
                    .to_str()
                    .is_none_or(|s| s.chars().any(char::is_control)))
        {
            return Err(Invalid);
        }
        if seen.insert(location.clone()) {
            ordered.push(location);
        }
        Ok(())
    };
    for root in directories {
        for name in ["skill", "skills"] {
            add(Location::Directory(root.join(name)))?;
        }
    }
    if let Some(items) = settings.values().get("skills") {
        for value in items.as_array().ok_or(Invalid)? {
            let raw = value
                .as_str()
                .filter(|v| !v.trim().is_empty())
                .ok_or(Invalid)?;
            if let Ok(url) = Url::parse(raw)
                && matches!(url.scheme(), "http" | "https")
            {
                add(Location::Catalog(super::catalog::base(raw)?))?;
            } else {
                let path = if let Some(rest) = raw.strip_prefix("~/") {
                    if Path::new(rest).is_absolute() {
                        return Err(Invalid);
                    }
                    home.ok_or(Invalid)?.join(rest)
                } else {
                    workspace.join(raw)
                };
                add(Location::Directory(path))?;
            }
        }
    }
    Ok(ordered)
}
