use super::{Api, Error, parameter, segment};
use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, percent_decode_str, utf8_percent_encode};
use std::collections::{BTreeMap, BTreeSet};

const ESCAPE: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'_')
    .remove(b'.')
    .remove(b'~');

pub(super) fn valid(path: &str) -> bool {
    let Some(path) = path.strip_prefix('/') else {
        return false;
    };
    let mut fields = BTreeSet::new();
    let mut parts = path.split('/').peekable();
    while let Some(part) = parts.next() {
        if part == "*" {
            return parts.peek().is_none();
        }
        if let Some(key) = parameter(part) {
            if !fields.insert(key) {
                return false;
            }
        } else if !segment(part) {
            return false;
        }
    }
    true
}

pub(super) fn append(out: &mut String, key: &str, value: &str) -> Result<(), Error> {
    let mut parts = value.split('/').peekable();
    while let Some(part) = parts.next() {
        if matches!(part, "" | "." | "..")
            || part.contains(['\\', '%', '?', '#'])
            || part.chars().any(char::is_control)
            || (key == "*" && part.contains(':'))
            || (key != "*" && parts.peek().is_some())
        {
            return Err(Error::Parameters);
        }
        for piece in utf8_percent_encode(part, ESCAPE) {
            out.push_str(piece);
        }
        if parts.peek().is_some() {
            out.push('/');
        }
    }
    Ok(())
}

/// An inbound operation and its decoded, canonical path values. The
/// application owns request authentication, authorization and body validation.
pub struct Route<'a> {
    pub operation: &'a str,
    pub ids: BTreeMap<&'a str, String>,
}

fn capture<'a>(template: &'a str, path: &str) -> Option<(Vec<u8>, BTreeMap<&'a str, String>)> {
    let mut values = BTreeMap::new();
    let mut rank = Vec::new();
    let mut input = path.strip_prefix('/')?.split('/');
    for part in template[1..].split('/') {
        let value = input.next()?;
        if part == "*" {
            rank.push(0);
            let mut tail = value.to_owned();
            for next in input.by_ref() {
                tail.push('/');
                tail.push_str(next);
            }
            values.insert("*", tail);
        } else if let Some(key) = parameter(part) {
            rank.push(1);
            values.insert(key, value.to_owned());
        } else if part == value {
            rank.push(2);
        } else {
            return None;
        }
    }
    input.next().is_none().then_some((rank, values))
}

impl<'a> Api<'a> {
    /// Bind an inbound canonical, encoded path to a single operation.
    /// Pass the path alone, before any router rewrites it. Literal segments
    /// take precedence over parameters and trailing wildcards. Reject
    /// ambiguous matches and encoded separators before dispatch.
    ///
    /// # Errors
    /// Refuses invalid paths, unknown routes and ambiguous templates.
    pub fn route(&self, method: &str, path: &str) -> Result<Route<'a>, Error> {
        if !path.starts_with('/') || path.len() > 65536 {
            return Err(Error::Parameters);
        }
        let mut best = None;
        let mut ambiguous = false;
        for (operation, op) in &self.operations {
            if op.method != method {
                continue;
            }
            let Some((rank, ids)) = capture(op.template, path) else {
                continue;
            };
            if let Some((prior, _)) = &best {
                if prior == &rank {
                    ambiguous = true;
                    continue;
                }
                if prior > &rank {
                    continue;
                }
            }
            ambiguous = false;
            best = Some((rank, Route { operation, ids }));
        }
        if ambiguous {
            return Err(Error::Catalog);
        }
        let (_, mut route) = best.ok_or(Error::Operation)?;
        for (key, value) in &mut route.ids {
            let decoded = percent_decode_str(value)
                .decode_utf8()
                .map_err(|_| Error::Parameters)?;
            let mut encoded = String::new();
            append(&mut encoded, key, &decoded)?;
            if encoded != *value {
                return Err(Error::Parameters);
            }
            *value = decoded.into_owned();
        }
        Ok(route)
    }
}
