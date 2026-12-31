//! IDs carry a display segment and a safe extension. Only server-side
//! ownership records can authorize a file, even when segments collide.
use super::invalid;
use crate::{Result, storage::hex};
use serde_json::Value;

fn extension(text: &str) -> bool {
    (1..=10).contains(&text.len()) && text.bytes().all(|b| b.is_ascii_alphanumeric())
}

fn suffix(meta: &Value) -> Result<String> {
    if meta["type"] != "file" {
        return Ok(String::new());
    }
    let name = meta["name"].as_str().ok_or_else(invalid)?;
    let ext = name
        .rsplit_once('.')
        .filter(|(stem, ext)| {
            !stem.is_empty() && extension(ext) && !ext.eq_ignore_ascii_case("part")
        })
        .map_or_else(|| "bin".into(), |(_, ext)| ext.to_ascii_lowercase());
    Ok(format!("-{ext}"))
}

fn segment(thread: &str) -> Result<String> {
    let mut slug = String::new();
    for ch in thread.chars() {
        if ch.is_ascii_alphanumeric() || (ch == '_' && !slug.is_empty()) {
            slug.push(ch.to_ascii_lowercase());
        } else if !slug.is_empty() && !slug.ends_with('-') {
            slug.push('-');
        }
        if slug.len() == 80 {
            break;
        }
    }
    match slug.trim_end_matches(['-', '_']) {
        "" => Err(invalid()),
        "pending" => Ok("_pending".into()),
        value => Ok(value.to_owned()),
    }
}

pub(super) fn fresh(thread: Option<&str>, meta: &Value) -> Result<String> {
    let mut raw = [0; 16];
    getrandom::fill(&mut raw).map_err(|_| invalid())?;
    raw[6] = (raw[6] & 15) | 64;
    raw[8] = (raw[8] & 63) | 128;
    let uuid = hex(&raw);
    let prefix = thread.map_or_else(|| Ok("pending".to_owned()), segment)?;
    let ext = suffix(meta)?;
    Ok(format!(
        "{prefix}-{}-{}-{}-{}-{}{ext}",
        &uuid[..8],
        &uuid[8..12],
        &uuid[12..16],
        &uuid[16..20],
        &uuid[20..]
    ))
}

pub(super) fn pending(id: &str) -> bool {
    let Some((uuid, ext)) = id
        .strip_prefix("pending-")
        .and_then(|rest| rest.split_at_checked(36))
    else {
        return false;
    };
    uuid.bytes().enumerate().all(|(i, b)| {
        if matches!(i, 8 | 13 | 18 | 23) {
            b == b'-'
        } else {
            b.is_ascii_hexdigit()
        }
    }) && (ext.is_empty() || ext.strip_prefix('-').is_some_and(extension))
}
