//! Shared Hub errors, filesystem observations, record families, hashing and tracing.
//! No workspace registry, lifecycle admission or manager authority lives here.
mod error;
pub mod filesystem;
pub mod hash;
pub mod records;
pub mod trace;
pub use error::{Error, MAX_FAILURE_MESSAGE_CHARS, Result};

/// `text` on one line, control characters replaced by spaces, cut to `limit` characters.
#[must_use]
pub fn one_line(text: &str, limit: usize) -> String {
    text.chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .take(limit)
        .collect::<String>()
        .trim()
        .to_owned()
}
