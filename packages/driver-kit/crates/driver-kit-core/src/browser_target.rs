//! Browser connection identity syntax, independent of engine lifetimes.
use crate::error::{Error, Result};
use uuid::Uuid;
#[must_use]
pub fn target(connection: Uuid) -> String {
    format!("{TARGET_PREFIX}{connection}")
}
pub const TARGET_PREFIX: &str = "browser:";

/// The browser connection a `browser:` target ID names.
/// # Errors
/// Rejects target identifiers without the `browser:` prefix or a valid UUID.
pub fn connection(target: &str) -> Result<Uuid> {
    target
        .strip_prefix(TARGET_PREFIX)
        .and_then(|id| Uuid::parse_str(id).ok())
        .ok_or_else(|| {
            Error::invalid("A browser targetId is browser:<connectionId> from browser_connect")
        })
}
