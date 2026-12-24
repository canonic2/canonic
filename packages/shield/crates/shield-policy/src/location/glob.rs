//! Request-scoped shell pathname expansion of one unquoted word: the folder
//! listings the shell itself reads, so policy decides the arguments it runs.

use super::{ReadAccess, WorkingFiles, protected_roots, resolve_existing};
use crate::policy::Error;
use std::{
    collections::BTreeSet,
    fs,
    io::ErrorKind,
    path::{Path, PathBuf},
};

const ENTRIES: usize = 4096;
const MATCHES: usize = 256;
const STARS: usize = 8;

/// The words a pattern becomes.
pub(crate) struct Expansion {
    /// The files of both shells.
    pub(crate) words: Vec<String>,
    /// What Bash and zsh each pass, when that differs.
    pub(crate) readings: Option<[Vec<String>; 2]>,
}

/// The folders that patterns in one command may list.
pub(crate) struct Folders<'a> {
    pub(crate) cwd: &'a Path,
    pub(crate) access: &'a ReadAccess<'a>,
    pub(crate) scope: Option<&'a WorkingFiles>,
    /// Resolved files that may exist by the time the shell lists a folder.
    pub(crate) created: &'a BTreeSet<PathBuf>,
    pub(crate) checkpoint: &'a dyn Fn() -> Result<(), Error>,
}

impl Folders<'_> {
    /// Expand `pattern` as Bash and zsh do with their default options, which
    /// differ for `**/`: Bash reads it as `*/`, zsh as any depth of folders,
    /// none included. Nothing matching keeps the word, since Bash then passes
    /// it unchanged. `None` means the result could not be established: a
    /// folder to list outside the approved read roots and the agent's working
    /// files, a denied or protected one, matching that depends on the locale,
    /// a possible match in `created`, or more entries than the bound, counted
    /// for each shell over every folder it lists.
    pub(crate) fn expand(&self, pattern: &str) -> Result<Option<Expansion>, Error> {
        // zsh follows links for `***/`, and `**//` has no single reading.
        if pattern.contains("***/") || pattern.contains("**//") {
            return Ok(None);
        }
        let Some(mut words) = self.matches(pattern, false)? else {
            return Ok(None);
        };
        let unmatched = |mut words: Vec<String>| {
            if words.is_empty() {
                words.push(pattern.to_owned());
            }
            words
        };
        let mut readings = None;
        if pattern.split_inclusive('/').any(|part| part == "**/") {
            let Some(recursive) = self.matches(pattern, true)? else {
                return Ok(None);
            };
            if words != recursive {
                readings = Some([unmatched(words.clone()), unmatched(recursive.clone())]);
                words.extend(recursive);
                words.sort_unstable();
                words.dedup();
            }
            if words.len() > MATCHES {
                return Ok(None);
            }
        }
        Ok(Some(Expansion {
            words: unmatched(words),
            readings,
        }))
    }

    /// The sorted paths that match, where `recursive` reads `**/` as zsh does.
    fn matches(&self, pattern: &str, recursive: bool) -> Result<Option<Vec<String>>, Error> {
        (self.checkpoint)()?;
        if pattern.matches('*').count() > STARS || !self.cwd.is_dir() {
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
                    let created = |path: &String| {
                        self.created
                            .contains(&resolve_existing(&self.cwd.join(path)))
                    };
                    if !self.created.is_empty() && paths.iter().any(created) {
                        return Ok(None);
                    }
                    paths.retain(|path| fs::symlink_metadata(self.cwd.join(path)).is_ok());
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
            let found = if recursive && part == "**/" {
                self.descend(paths, &mut entries)?
            } else {
                self.step(&paths, part, name, &mut entries)?
            };
            let Some(found) = found else {
                return Ok(None);
            };
            paths = found;
        }
        paths.retain(|path| !path.is_empty());
        paths.sort_unstable();
        Ok(Some(paths))
    }

    /// Each path extended by the entries of its folder that match one pattern
    /// component, `name`, written as `part` with the slashes after it.
    fn step(
        &self,
        paths: &[String],
        part: &str,
        name: &str,
        entries: &mut usize,
    ) -> Result<Option<Vec<String>>, Error> {
        let mut found = Vec::new();
        for prefix in paths {
            let folder = resolve_existing(&self.cwd.join(prefix));
            if !self.listable(&folder) {
                return Ok(None);
            }
            // A created output is a file, so it can't match before a slash.
            if !part.ends_with('/')
                && self.created.iter().any(|path| {
                    path.parent() == Some(&folder)
                        && path
                            .file_name()
                            .and_then(|file| file.to_str())
                            .is_none_or(|file| lists(name, file) != Some(false))
                })
            {
                return Ok(None);
            }
            let Some(names) = list(&folder, name, entries, self.checkpoint)? else {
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
        Ok(Some(found))
    }

    /// The folders in `paths` and every folder below them, as zsh walks `**/`:
    /// without hidden folders or links.
    fn descend(
        &self,
        mut paths: Vec<String>,
        entries: &mut usize,
    ) -> Result<Option<Vec<String>>, Error> {
        paths.retain(|path| self.cwd.join(path).is_dir());
        let mut found = BTreeSet::new();
        while let Some(prefix) = paths.pop() {
            let folder = resolve_existing(&self.cwd.join(&prefix));
            if !self.listable(&folder) || prefix.len() > 4096 {
                return Ok(None);
            }
            let Some(names) = list(&folder, "*", entries, self.checkpoint)? else {
                return Ok(None);
            };
            for entry in names {
                if fs::symlink_metadata(folder.join(&entry)).is_ok_and(|entry| entry.is_dir()) {
                    let path = format!("{prefix}{entry}/");
                    if !found.contains(&path) {
                        paths.push(path);
                    }
                }
            }
            found.insert(prefix);
        }
        Ok(Some(found.into_iter().collect()))
    }

    /// Whether the agent may read the names in `folder`.
    fn listable(&self, folder: &Path) -> bool {
        // Working files, such as temporary folders, read like approved roots.
        let working = self
            .scope
            .is_some_and(|scope| scope.roots(true).any(|root| folder.starts_with(root)));
        // A read-only working folder, such as a session's output, stays readable
        // inside the agent's protected folder.
        let readable = |protected: &Path| {
            self.scope.is_some_and(|scope| {
                scope
                    .read
                    .iter()
                    .any(|root| root.starts_with(protected) && folder.starts_with(root))
            })
        };
        (working || self.access.approved(folder))
            && self.access.denied(folder, false).is_none()
            && !protected_roots(self.scope)
                .iter()
                .any(|root| folder.starts_with(root) && !readable(root))
    }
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
    let mut names = Vec::new();
    for entry in listing {
        checkpoint()?;
        *entries += 1;
        let Some(entry) = entry
            .ok()
            .and_then(|entry| entry.file_name().into_string().ok())
            .filter(|_| *entries <= ENTRIES)
        else {
            return Ok(None);
        };
        match lists(pattern, &entry) {
            Some(true) => names.push(entry),
            Some(false) => {}
            None => return Ok(None),
        }
    }
    Ok(Some(names))
}

/// Whether a shell lists the entry `name` for one pattern component. `None`
/// when that depends on the locale.
fn lists(pattern: &str, name: &str) -> Option<bool> {
    // A leading dot matches only a pattern's literal leading dot.
    if name.starts_with('.') && !pattern.starts_with('.') {
        return Some(false);
    }
    // Only `*` matches the same names in every locale.
    if pattern.contains(['?', '[']) && !name.is_ascii() {
        return None;
    }
    matches(pattern.as_bytes(), name.as_bytes())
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
