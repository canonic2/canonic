//! Names that mean the same file on every platform.
//!
//! Settings can travel between computers, so a name must not depend on letter
//! case, on a separator or on a character one filesystem refuses.

use crate::{Error, Result};

/// The longest name, including its `/`. Windows limits a whole path to about
/// 260 characters, and the folder itself needs some of them.
const MAX_NAME: usize = 128;
/// Windows opens these devices whatever the folder or extension.
const DEVICES: [&str; 4] = ["con", "prn", "aux", "nul"];

/// Whether `text` can name one file or folder.
pub(crate) fn is_segment(text: &str) -> bool {
    text.len() <= MAX_NAME
        && text.starts_with(|first: char| first.is_ascii_lowercase() || first.is_ascii_digit())
        && !text.ends_with('.')
        && text
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '.' | '-' | '_'))
        && !is_device(text)
}

fn is_device(text: &str) -> bool {
    let stem = text.split('.').next().unwrap_or(text);
    DEVICES.contains(&stem)
        || stem
            .strip_prefix("com")
            .or_else(|| stem.strip_prefix("lpt"))
            .is_some_and(|port| matches!(port.as_bytes(), [b'0'..=b'9']))
}

/// Check a single name.
pub(crate) fn segment(text: &str) -> Result<&str> {
    if is_segment(text) {
        Ok(text)
    } else {
        Err(Error::InvalidName(text.to_owned()))
    }
}

/// Check every part of a `/`-separated name.
pub(crate) fn path(text: &str) -> Result<&str> {
    if text.len() <= MAX_NAME && text.split('/').all(is_segment) {
        Ok(text)
    } else {
        Err(Error::InvalidName(text.to_owned()))
    }
}

#[cfg(test)]
mod tests {
    use super::{is_segment, path};

    #[test]
    fn names_that_differ_between_platforms_are_refused() {
        for name in ["bank.json", "acme-2", "0", "a_b.c", "console", "com10"] {
            assert!(is_segment(name), "{name}");
        }
        for name in [
            "", ".", "..", ".hidden", "-flag", "Bank", "bank ", "bank.", "a\\b", "a:b", "é", "nul",
            "nul.json", "com1", "lpt9.txt",
        ] {
            assert!(!is_segment(name), "{name}");
        }
        assert!(is_segment(&"a".repeat(128)));
        assert!(!is_segment(&"a".repeat(129)));
    }

    #[test]
    fn a_path_cannot_leave_its_folder() {
        assert!(path("credentials/bank.json").is_ok());
        for name in ["/bank", "bank/", "a//b", "../bank", "a/../b"] {
            assert!(path(name).is_err(), "{name}");
        }
        // The limit covers the whole name, not each part.
        let half = "a".repeat(64);
        assert!(path(&format!("{half}/{}", &half[1..])).is_ok());
        assert!(path(&format!("{half}/{half}")).is_err());
    }
}
