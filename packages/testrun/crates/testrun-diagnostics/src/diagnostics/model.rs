//! Shared diagnostic label validation.
use crate::error::{Error, Result};
pub fn label(value: &str, max: usize) -> Result<()> {
    if value.is_empty() || value.len() > max || value.chars().any(char::is_control) {
        return Err(Error::invalid(format!(
            "Expected 1..{max} bytes without control characters"
        )));
    }
    Ok(())
}
