//! Request-scoped enumeration of one literal project directory for shell readers.

use super::{WorkingFiles, hidden, protected_roots};
use crate::policy::Error;
use std::{fs, path::Path};

/// Evaluate permission on the returned paths through the normal argv model.
/// Ambiguous dot or case matching, incomplete walks and empty matches stay opaque.
pub(crate) fn reader_matches(
    cwd: &Path,
    project: &Path,
    directory: &str,
    fragments: (&str, &str),
    scope: Option<&WorkingFiles>,
    budget: &mut usize,
    checkpoint: &dyn Fn() -> Result<(), Error>,
) -> Result<Option<Vec<String>>, Error> {
    checkpoint()?;
    let parent = cwd.join(directory);
    if !parent
        .strip_prefix(project)
        .is_ok_and(|relative| !hidden(relative))
    {
        return Ok(None);
    }
    let (Ok(project), Ok(resolved)) = (project.canonicalize(), parent.canonicalize()) else {
        return Ok(None);
    };
    if !resolved
        .strip_prefix(project)
        .is_ok_and(|relative| !hidden(relative))
        || protected_roots(scope)
            .iter()
            .any(|path| resolved.starts_with(path))
    {
        return Ok(None);
    }
    let Ok(entries) = fs::read_dir(resolved) else {
        return Ok(None);
    };
    let (prefix, suffix) = fragments;
    let lower_prefix = prefix.to_ascii_lowercase();
    let lower_suffix = suffix.to_ascii_lowercase();
    let mut paths = Vec::new();
    for entry in entries {
        checkpoint()?;
        let Some(remaining) = budget.checked_sub(1) else {
            return Ok(None);
        };
        *budget = remaining;
        let Some(name) = entry
            .ok()
            .and_then(|entry| entry.file_name().into_string().ok())
        else {
            return Ok(None);
        };
        // A non-default dotglob or nocaseglob can add paths. Retain review
        // when those modes could change the matched set.
        if !(name.is_ascii() || prefix.is_empty() && suffix.is_empty()) {
            return Ok(None);
        }
        let matches = |name: &str, prefix: &str, suffix: &str| {
            name.strip_prefix(prefix)
                .is_some_and(|rest| rest.ends_with(suffix))
        };
        if !matches(&name, prefix, suffix) {
            if matches(&name.to_ascii_lowercase(), &lower_prefix, &lower_suffix) {
                return Ok(None);
            }
            continue;
        }
        if name.starts_with('.') {
            return Ok(None);
        }
        let path = format!("{directory}/{name}");
        if path.len() > 4096 {
            return Ok(None);
        }
        paths.push(path);
    }
    paths.sort_unstable();
    Ok((!paths.is_empty()).then_some(paths))
}
