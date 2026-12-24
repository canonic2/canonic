//! Plan a conditional single-range file response after authorization.
//! Supply parsed HTTP dates with second precision. Read from the same open
//! file used to obtain metadata. The host controls disclosure and caching.
use std::ops::Range;

/// Metadata for a single representation. Use a quoted entity tag derived
/// from this representation and stable for its lifetime.
pub struct Representation<'a> {
    pub size: u64,
    pub etag: &'a str,
    pub last_modified: Option<i64>,
}

#[derive(Default)]
pub struct Conditions<'a> {
    pub range: Option<&'a str>,
    /// Already parsed tags, including a possible wildcard. An absent
    /// condition differs from an empty list.
    pub if_none_match: Option<&'a [&'a str]>,
    pub if_modified_since: Option<i64>,
    pub if_range: Option<Validator<'a>>,
}

#[derive(Clone, Copy)]
pub enum Validator<'a> {
    Tag(&'a str),
    Date(i64),
}

/// The selected status, exact content range and half-open byte window.
#[derive(Debug, PartialEq, Eq)]
pub struct Selection {
    pub status: u16,
    pub content_range: Option<String>,
    pub bytes: Range<u64>,
}

impl Representation<'_> {
    /// Conditional freshness checks take precedence over Range. Malformed or
    /// multiple ranges select the full file, while a valid range outside
    /// the file selects 416. Never combine bytes from different validators.
    #[must_use]
    pub fn select(&self, query: &Conditions<'_>) -> Selection {
        let size = self.size;
        let fresh = match query.if_none_match {
            Some(tags) => tags
                .iter()
                .any(|tag| *tag == "*" || weak(tag) == weak(self.etag)),
            None => query
                .if_modified_since
                .zip(self.last_modified)
                .is_some_and(|(since, modified)| modified <= since),
        };
        if fresh {
            return Selection {
                status: 304,
                content_range: None,
                bytes: 0..0,
            };
        }
        let matches = match query.if_range {
            None => true,
            Some(Validator::Tag(tag)) => !tag.starts_with("W/") && tag == self.etag,
            Some(Validator::Date(date)) => self.last_modified == Some(date),
        };
        if let Some(bytes) = query
            .range
            .filter(|_| matches)
            .and_then(|s| bounds(s, size))
        {
            if bytes.is_empty() {
                return Selection {
                    status: 416,
                    content_range: Some(format!("bytes */{size}")),
                    bytes: 0..0,
                };
            }
            return Selection {
                status: 206,
                content_range: Some(format!("bytes {}-{}/{size}", bytes.start, bytes.end - 1)),
                bytes,
            };
        }
        Selection {
            status: 200,
            content_range: None,
            bytes: 0..size,
        }
    }
}

fn weak(tag: &str) -> &str {
    tag.strip_prefix("W/").unwrap_or(tag)
}

// Larger positions still have a defined relation to the representation.
// Compare digit strings before saturating at the largest supported length.
fn digits(s: &str) -> Option<&str> {
    if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let trimmed = s.trim_start_matches('0');
    Some(if trimmed.is_empty() { "0" } else { trimmed })
}

fn number(s: &str) -> u64 {
    s.parse().unwrap_or(u64::MAX)
}

fn bounds(input: &str, size: u64) -> Option<Range<u64>> {
    let (unit, span) = input.trim().split_once('=')?;
    if !unit.eq_ignore_ascii_case("bytes") {
        return None;
    }
    let (first, last) = span.trim().split_once('-')?;
    if first.is_empty() {
        return Some(size.saturating_sub(number(digits(last)?))..size);
    }
    let start = digits(first)?;
    let end = if last.is_empty() {
        size
    } else {
        let last = digits(last)?;
        if (last.len(), last) < (start.len(), start) {
            return None;
        }
        number(last).saturating_add(1).min(size)
    };
    Some(number(start).min(size)..end)
}
