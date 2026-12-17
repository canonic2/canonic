//! Request-scoped Bash pathname expansion of one unquoted word: the folder
//! listing the shell itself reads, so policy decides the arguments it runs.

use super::{ReadAccess, WorkingFiles, protected_roots, resolve_existing};
use crate::policy::Error;
use std::{fs, path::Path};

const ENTRIES: usize = 4096;
const MATCHES: usize = 256;
const STARS: usize = 8;

/// Expand `pattern` as Bash does with its default options. Nothing matching
/// keeps the word, since Bash then passes it unchanged. `None` means the
/// result could not be established: a wildcard in a folder name, a folder
/// outside the approved read roots, a denied or protected folder, matching
/// that depends on the locale, or more entries than the bound.
pub(crate) fn expand(
    pattern: &str,
    cwd: &Path,
    access: &ReadAccess<'_>,
    scope: Option<&WorkingFiles>,
    checkpoint: &dyn Fn() -> Result<(), Error>,
) -> Result<Option<Vec<String>>, Error> {
    checkpoint()?;
    let (prefix, name) = pattern
        .rfind('/')
        .map_or(("", pattern), |slash| pattern.split_at(slash + 1));
    if name.is_empty()
        || prefix.contains(['*', '?', '['])
        || name.matches('*').count() > STARS
        // `.` and `..` never come from a listing, but Bash may match them.
        || name.starts_with('.')
            && [".", ".."]
                .iter()
                .any(|dot| matches(name.as_bytes(), dot.as_bytes()) != Some(false))
    {
        return Ok(None);
    }
    let folder = resolve_existing(&cwd.join(prefix));
    if !access.approved(&folder)
        || access.denied(&folder, false).is_some()
        || protected_roots(scope)
            .iter()
            .any(|root| folder.starts_with(root))
    {
        return Ok(None);
    }
    let Ok(entries) = fs::read_dir(&folder) else {
        return Ok(None);
    };
    // Only `*` matches the same names in every locale.
    let any_name = !name.contains(['?', '[']);
    let mut paths = Vec::new();
    for (count, entry) in entries.enumerate() {
        checkpoint()?;
        let Some(entry) = entry
            .ok()
            .and_then(|entry| entry.file_name().into_string().ok())
            .filter(|entry| count < ENTRIES && (any_name || entry.is_ascii()))
        else {
            return Ok(None);
        };
        // A leading dot matches only a pattern's literal leading dot.
        if entry.starts_with('.') && !name.starts_with('.') {
            continue;
        }
        match matches(name.as_bytes(), entry.as_bytes()) {
            Some(true) if paths.len() < MATCHES && prefix.len() + entry.len() <= 4096 => {
                paths.push(format!("{prefix}{entry}"));
            }
            Some(false) => {}
            _ => return Ok(None),
        }
    }
    paths.sort_unstable();
    Ok(Some(if paths.is_empty() {
        vec![pattern.to_owned()]
    } else {
        paths
    }))
}

/// Bash's `*`, `?` and `[...]` over ASCII names. `None` for bracket forms
/// whose members depend on the locale: letter ranges and character classes.
fn matches(pattern: &[u8], name: &[u8]) -> Option<bool> {
    match pattern.split_first() {
        None => Some(name.is_empty()),
        Some((b'*', rest)) => {
            for start in 0..=name.len() {
                if matches(rest, &name[start..])? {
                    return Some(true);
                }
            }
            Some(false)
        }
        Some((b'?', rest)) => match name.split_first() {
            Some((_, tail)) => matches(rest, tail),
            None => Some(false),
        },
        Some((b'[', rest)) => {
            let (member, rest) = bracket(rest)?;
            match name.split_first() {
                Some((byte, tail)) if member(*byte) => matches(rest, tail),
                _ => Some(false),
            }
        }
        Some((byte, rest)) => match name.split_first() {
            Some((first, tail)) if first == byte => matches(rest, tail),
            _ => Some(false),
        },
    }
}

/// One bracket expression after its `[`: a membership test and the rest of
/// the pattern. Only digit ranges are accepted.
fn bracket(pattern: &[u8]) -> Option<(impl Fn(u8) -> bool + '_, &[u8])> {
    let (negated, body) = match pattern.first() {
        Some(b'!' | b'^') => (true, &pattern[1..]),
        _ => (false, pattern),
    };
    // A `]` first is a member, not the end.
    let end = body.iter().skip(1).position(|byte| *byte == b']')? + 1;
    let (set, rest) = (&body[..end], &body[end + 1..]);
    if set.contains(&b'[') {
        return None;
    }
    let mut position = 0;
    while position < set.len() {
        if set.get(position + 1) == Some(&b'-') && position + 2 < set.len() {
            if !set[position].is_ascii_digit() || !set[position + 2].is_ascii_digit() {
                return None;
            }
            position += 3;
        } else {
            position += 1;
        }
    }
    let member = move |byte: u8| {
        let mut found = false;
        let mut position = 0;
        while position < set.len() {
            if set.get(position + 1) == Some(&b'-') && position + 2 < set.len() {
                found |= (set[position]..=set[position + 2]).contains(&byte);
                position += 3;
            } else {
                found |= set[position] == byte;
                position += 1;
            }
        }
        found != negated
    };
    Some((member, rest))
}

#[cfg(test)]
mod tests {
    use super::matches;

    #[test]
    fn patterns_match_as_bash_does_for_ascii_names() {
        for (pattern, name, expected) in [
            ("*.rs", "paths.rs", Some(true)),
            ("paths*.rs", "paths.rs", Some(true)),
            ("paths*.rs", "git.rs", Some(false)),
            ("a?c", "abc", Some(true)),
            ("a?c", "ac", Some(false)),
            ("[ab]x", "bx", Some(true)),
            ("[!ab]x", "bx", Some(false)),
            ("[]a]", "]", Some(true)),
            ("v[0-9]", "v7", Some(true)),
            ("v[a-z]", "vb", None),
            ("[[:alpha:]]", "a", None),
            ("--include=*.yml", "--include=x.yml", Some(true)),
        ] {
            assert_eq!(
                matches(pattern.as_bytes(), name.as_bytes()),
                expected,
                "{pattern} {name}"
            );
        }
    }
}
