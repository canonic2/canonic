//! Request-scoped Bash pathname expansion of one unquoted word: the folder
//! listings the shell itself reads, so policy decides the arguments it runs.

use super::{ReadAccess, WorkingFiles, protected_roots, resolve_existing};
use crate::policy::Error;
use std::{fs, io::ErrorKind, path::Path};

const ENTRIES: usize = 4096;
const MATCHES: usize = 256;
const STARS: usize = 8;

/// Expand `pattern` as Bash does with its default options. Nothing matching
/// keeps the word, since Bash then passes it unchanged. `None` means the
/// result could not be established: a folder to list outside the approved read
/// roots and the agent's working files, a denied or protected one, matching
/// that depends on the locale, or more entries than the bound, counted over
/// every folder listed.
pub(crate) fn expand(
    pattern: &str,
    cwd: &Path,
    access: &ReadAccess<'_>,
    scope: Option<&WorkingFiles>,
    checkpoint: &dyn Fn() -> Result<(), Error>,
) -> Result<Option<Vec<String>>, Error> {
    checkpoint()?;
    if pattern.matches('*').count() > STARS || !cwd.is_dir() {
        return Ok(None);
    }
    let mut paths = vec![String::new()];
    let mut entries = 0;
    let mut matched = false;
    for part in pattern.split_inclusive('/') {
        let name = part.trim_end_matches('/');
        if !name.contains(['*', '?', '[']) {
            for path in &mut paths {
                path.push_str(part);
            }
            // Below a matched folder, only names that exist are matches.
            if matched {
                paths.retain(|path| fs::symlink_metadata(cwd.join(path)).is_ok());
            }
            continue;
        }
        // `.` and `..` never come from a listing, but Bash may match them.
        if name.starts_with('.')
            && [".", ".."]
                .iter()
                .any(|dot| matches(name.as_bytes(), dot.as_bytes()) != Some(false))
        {
            return Ok(None);
        }
        matched = true;
        let mut found = Vec::new();
        for prefix in paths {
            let folder = resolve_existing(&cwd.join(&prefix));
            // Working files, such as temporary folders, read like approved roots.
            let working =
                scope.is_some_and(|scope| scope.roots(true).any(|root| folder.starts_with(root)));
            // A read-only working folder, such as a session's output, stays readable
            // inside the agent's protected folder.
            let readable = |protected: &Path| {
                scope.is_some_and(|scope| {
                    scope
                        .read
                        .iter()
                        .any(|root| root.starts_with(protected) && folder.starts_with(root))
                })
            };
            if !(working || access.approved(&folder))
                || access.denied(&folder, false).is_some()
                || protected_roots(scope)
                    .iter()
                    .any(|root| folder.starts_with(root) && !readable(root))
            {
                return Ok(None);
            }
            let Some(names) = list(&folder, name, &mut entries, checkpoint)? else {
                return Ok(None);
            };
            for entry in names {
                // Only a folder, or a link to one, matches before a slash.
                if part.ends_with('/') && !folder.join(&entry).is_dir() {
                    continue;
                }
                let path = format!("{prefix}{entry}{}", &part[name.len()..]);
                if found.len() == MATCHES || path.len() > 4096 {
                    return Ok(None);
                }
                found.push(path);
            }
        }
        paths = found;
    }
    paths.sort_unstable();
    Ok(Some(if paths.is_empty() {
        vec![pattern.to_owned()]
    } else {
        paths
    }))
}

/// The names in `folder` that match `pattern`; a missing folder has none.
fn list(
    folder: &Path,
    pattern: &str,
    entries: &mut usize,
    checkpoint: &dyn Fn() -> Result<(), Error>,
) -> Result<Option<Vec<String>>, Error> {
    let listing = match fs::read_dir(folder) {
        Ok(listing) => listing,
        Err(error) if matches!(error.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => {
            return Ok(Some(Vec::new()));
        }
        Err(_) => return Ok(None),
    };
    // Only `*` matches the same names in every locale.
    let any_name = !pattern.contains(['?', '[']);
    let mut names = Vec::new();
    for entry in listing {
        checkpoint()?;
        *entries += 1;
        let Some(entry) = entry
            .ok()
            .and_then(|entry| entry.file_name().into_string().ok())
            .filter(|entry| *entries <= ENTRIES && (any_name || entry.is_ascii()))
        else {
            return Ok(None);
        };
        // A leading dot matches only a pattern's literal leading dot.
        if entry.starts_with('.') && !pattern.starts_with('.') {
            continue;
        }
        match matches(pattern.as_bytes(), entry.as_bytes()) {
            Some(true) => names.push(entry),
            Some(false) => {}
            None => return Ok(None),
        }
    }
    Ok(Some(names))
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
