//! Retry hints are untrusted timing metadata, never permission to send.
use super::Provider;
use serde_json::Value;
use time::{OffsetDateTime, format_description::well_known::Rfc2822};

/// Pass the two raw HTTP header values and the receipt time in Unix
/// milliseconds. Ignore an invalid millisecond override. A negative
/// seconds value cannot be interpreted as a calendar date.
#[must_use]
pub fn retry_after_ms(millis: Option<&str>, retry_after: Option<&str>, now_ms: u64) -> Option<u64> {
    if let Some(value) = millis.and_then(|v| v.trim().parse::<f64>().ok())
        && value.is_finite()
        && value >= 0.0
    {
        return Some(round_up(value));
    }
    let raw = retry_after?.trim();
    if let Ok(seconds) = raw.parse::<f64>() {
        return (seconds.is_finite() && seconds >= 0.0).then(|| round_up(seconds * 1000.0));
    }
    let when = OffsetDateTime::parse(raw, &Rfc2822)
        .ok()?
        .unix_timestamp_nanos()
        / 1_000_000;
    Some(u64::try_from(when).unwrap_or(0).saturating_sub(now_ms))
}

// Inputs are nonnegative. Rounding removes the fraction and conversion
// saturates when a large finite number of seconds overflows in milliseconds.
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn round_up(millis: f64) -> u64 {
    millis.ceil() as u64
}

impl Provider {
    /// Resolve an SDK reason using its original lowercase HTTP headers
    /// when available. This also corrects a spurious zero hint from a
    /// client that clamped negative values. Preserve a separately supplied
    /// delay when no retry header was recorded.
    #[must_use]
    pub fn resolve_at(reason: &Value, now_ms: u64) -> Option<Self> {
        let mut result = Self::resolve(reason)?;
        let headers = &reason["http"]["headers"];
        let millis = headers["retry-after-ms"].as_str();
        let seconds = headers["retry-after"].as_str();
        if millis.is_some() || seconds.is_some() {
            result.diagnostic.retry_after_ms = retry_after_ms(millis, seconds, now_ms);
        }
        Some(result)
    }
}
