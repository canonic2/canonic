//! Shared mobile input validation before dispatch to a platform.
use crate::ui::Point;
use canonic_driver_kit_core::error::{Error, Result};
use serde_json::Value;

pub const DELAY_MAX_MS: u64 = 60_000;

/// # Errors
/// Reject malformed URLs without restricting host-supported schemes.
pub fn url(url: &str) -> Result<&str> {
    let scheme = url.split_once(':').map_or("", |(scheme, _)| scheme);
    if url.len() > 4096
        || scheme.is_empty()
        || !scheme.starts_with(|c: char| c.is_ascii_alphabetic())
        || !scheme
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "+-.".contains(c))
        || url.chars().any(|c| c.is_control() || c.is_whitespace())
    {
        return Err(Error::invalid(
            "Invalid URL; supply a scheme and no whitespace, within 4096 bytes",
        ));
    }
    Ok(url)
}

/// # Errors
/// Require a normalized point in the named argument.
pub fn point(args: &Value, key: &str) -> Result<[f64; 2]> {
    let value = args
        .get(key)
        .ok_or_else(|| Error::invalid("A typed point is required"))?;
    Point::parse(value)
}

/// # Errors
/// Reject out-of-bounds coordinates, invalid targets and unbounded gestures.
pub fn validate_input(name: &str, args: &Value) -> Result<()> {
    validate_target(name, args)?;
    validate_duration(name, args)
}

/// # Errors
/// Reject invalid pointer targets and swipe endpoints.
pub fn validate_target(name: &str, args: &Value) -> Result<()> {
    if matches!(name, "tap" | "long_press") {
        crate::ui::semantic::validate_pointer(args)?;
    }
    if name == "swipe" {
        point(args, "from")?;
        point(args, "to")?;
    }
    Ok(())
}

/// # Errors
/// Reject a missing or unbounded gesture duration.
pub fn validate_duration(name: &str, args: &Value) -> Result<()> {
    if matches!(name, "long_press" | "swipe") {
        let duration = args["durationMs"].as_u64().ok_or_else(|| {
            Error::invalid("durationMs must be an integer between 0 and 10000 ms")
        })?;
        crate::ui::validate_gesture_duration(duration)?;
    }
    Ok(())
}
