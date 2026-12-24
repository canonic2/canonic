//! Thread references used by T3 Code message and listing protocols.
use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, percent_decode_str};
pub use url::Url;

pub mod thread;

const LIMIT: usize = 96 * 1024;
pub(super) const SEGMENT: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'.')
    .remove(b'_')
    .remove(b'-')
    .remove(b'~');

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum Error {
    #[error("Invalid or ambiguous link")]
    Invalid,
    #[error("Unrecognized origin or route")]
    Route,
}

const HOSTED: &str = "https://app.t3.codes";

fn check_address(raw: &str) -> Result<(), Error> {
    if raw.len() > LIMIT || raw.trim() != raw || raw.contains(char::is_control) || raw.contains('#')
    {
        return Err(Error::Invalid);
    }
    let address = raw.split('?').next().ok_or(Error::Invalid)?;
    let (_, rest) = address.split_once("://").ok_or(Error::Route)?;
    let mut parts = rest.split('/');
    let host = parts.next().ok_or(Error::Route)?;
    if host.is_empty() || host.contains(['@', '%']) || address.contains('\\') {
        return Err(Error::Route);
    }
    for segment in parts {
        let decoded = percent_decode_str(segment)
            .decode_utf8()
            .map_err(|_| Error::Invalid)?;
        if matches!(decoded.as_ref(), "." | "..")
            || decoded.contains(['/', '\\'])
            || decoded.contains(char::is_control)
        {
            return Err(Error::Invalid);
        }
    }
    Ok(())
}

fn parse(raw: &str) -> Result<Url, Error> {
    check_address(raw)?;
    Url::parse(raw).map_err(|_| Error::Invalid)
}

fn hidden(c: char) -> bool {
    if c.is_control() {
        return !matches!(c, '\n' | '\t');
    }
    matches!(c as u32,
        0xad | 0x34f | 0x61c | 0x115f | 0x1160 | 0x17b4 | 0x17b5 |
        0x180b..=0x180f | 0x200b | 0x200c | 0x200e | 0x200f |
        0x202a..=0x202e | 0x2060..=0x206f | 0x3164 | 0xfe00..=0xfe0d |
        0xfeff | 0xffa0 | 0xfff0..=0xfffb | 0x1bca0..=0x1bca3 |
        0x1d173..=0x1d17a | 0xe0000..=0xe0fff)
}

fn identifier(value: &str) -> Result<(), Error> {
    if value.is_empty()
        || value.len() > 512
        || value
            .chars()
            .any(|c| hidden(c) || matches!(c, '\t' | '\n' | '\u{200d}' | '\u{2028}' | '\u{2029}'))
    {
        return Err(Error::Invalid);
    }
    Ok(())
}
