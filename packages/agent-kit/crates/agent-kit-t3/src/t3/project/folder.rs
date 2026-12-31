//! Keep typed corrections separate from physical folder names.
use crate::relay::{Result, error};

#[derive(Clone, Copy)]
pub enum Origin {
    Typed,
    Picked,
}

/// Select the destination machine's path convention, even for a remote
/// client. This check does not resolve paths or establish containment.
#[derive(Clone, Copy)]
pub enum Style {
    Posix,
    Windows,
}

/// Preserve the original spelling, except for padding around typed input.
/// On POSIX a terminal space before a separator or a dot segment belongs
/// to the folder. T3 cannot represent it without risking another folder.
///
/// # Errors
/// Refuses an empty path, a NUL or an ambiguous POSIX folder. Keep the
/// original field editable instead of silently substituting a sibling.
pub fn check(path: &str, origin: Origin, style: Style) -> Result<&str> {
    let selected = match origin {
        Origin::Typed => path.trim(),
        Origin::Picked => path,
    };
    let invalid = || error("project_folder", "Invalid or ambiguous project folder");
    if selected.is_empty() || selected.contains('\0') {
        return Err(invalid());
    }
    if matches!(style, Style::Posix) {
        let mut parents = 0usize;
        for part in selected.rsplit('/') {
            match part {
                "" | "." => {}
                ".." => parents += 1,
                _ if parents > 0 => parents -= 1,
                _ if part.ends_with(char::is_whitespace) => return Err(invalid()),
                _ => break,
            }
        }
    }
    Ok(selected)
}
