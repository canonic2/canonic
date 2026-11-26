//! Bounded request-scoped observations for a physical find walk.

use super::{WorkingFiles, hidden, protected_roots};
use crate::policy::Error;
use std::{fs, path::Path};

pub(crate) fn regular_files(
    project: &Path,
    cwd: &Path,
    start: &str,
    scope: Option<&WorkingFiles>,
    checkpoint: &dyn Fn() -> Result<(), Error>,
) -> Result<Option<Vec<String>>, Error> {
    checkpoint()?;
    let root = cwd.join(start);
    let (Ok(project), Ok(physical_root)) = (project.canonicalize(), root.canonicalize()) else {
        return Ok(None);
    };
    let Ok(relative) = physical_root.strip_prefix(&project) else {
        return Ok(None);
    };
    // Preserve the physical walk: a symlink starting operand is not a file or
    // a traversable directory, even when its resolved target is in the project.
    if !fs::symlink_metadata(&root).is_ok_and(|meta| meta.is_file() || meta.is_dir()) {
        return Ok(None);
    }
    let start = Path::new(start);
    let written_relative = start.strip_prefix(&project).unwrap_or(start);
    // Inspection must not enumerate a private directory before enforcement can
    // protect it. Use direct requests for hidden or explicitly protected paths.
    if hidden(relative) || hidden(written_relative) {
        return Ok(None);
    }
    let protected = protected_roots(scope);

    let mut files = Vec::new();
    let mut entries = vec![(physical_root, start.to_path_buf())];
    let mut visited = 0;
    while let Some((path, operand)) = entries.pop() {
        checkpoint()?;
        visited += 1;
        if protected
            .iter()
            .any(|protected| path.starts_with(protected))
        {
            return Ok(None);
        }
        let Ok(metadata) = fs::symlink_metadata(&path) else {
            return Ok(None);
        };
        if metadata.is_file() {
            let Some(operand) = operand.to_str() else {
                return Ok(None);
            };
            if operand.chars().any(char::is_control) {
                return Ok(None);
            }
            files.push(operand.to_owned());
            // Keep room for wc's option in the ordinary argv model.
            if files.len() > 255 {
                return Ok(None);
            }
        } else if metadata.is_dir() {
            let Ok(children) = fs::read_dir(path) else {
                return Ok(None);
            };
            for child in children {
                checkpoint()?;
                let Ok(child) = child else {
                    return Ok(None);
                };
                let name = child.file_name();
                if visited + entries.len() >= 4096 || name.as_encoded_bytes().starts_with(b".") {
                    return Ok(None);
                }
                entries.push((child.path(), operand.join(name)));
            }
        }
        // A physical walk skips links and -type f excludes special files.
    }
    files.sort_unstable();
    Ok((!files.is_empty()).then_some(files))
}
