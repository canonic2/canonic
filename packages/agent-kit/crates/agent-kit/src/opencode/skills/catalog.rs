//! Remote catalog downloads. The application binds an authenticated
//! origin and refuses cross-origin redirects. Only relative URL paths leave
//! this module. Nothing writes project files.
use super::{Discovery, Invalid, frontmatter, storage};
use serde::Deserialize;
use std::collections::{BTreeMap, BTreeSet};
mod cache;
pub(super) use cache::base;
pub use cache::{Cache, Loaded, Request, Reuse};

#[derive(Deserialize)]
struct Index {
    skills: Vec<Raw>,
}

#[derive(Deserialize)]
struct Raw {
    name: String,
    #[serde(default, deserialize_with = "version")]
    version: String,
    files: Vec<String>,
}

pub struct Entry(Raw);

fn version<'de, D: serde::Deserializer<'de>>(input: D) -> Result<String, D::Error> {
    let text = String::deserialize(input)?;
    if text.trim().is_empty() {
        return Err(serde::de::Error::custom("missing version"));
    }
    Ok(text)
}

fn relative(file: &str, mode: Discovery) -> bool {
    if mode == Discovery::Strict {
        return file.split('/').all(segment);
    }
    file.split('/').all(|part| {
        let safe = |s: &str| {
            !matches!(s, "" | "." | ".." | ".opencode-version")
                && !s.contains(['\\', '/', ':', '?', '#'])
                && !s.chars().any(char::is_control)
        };
        part.trim() == part
            && safe(part)
            && percent_encoding::percent_decode_str(part)
                .decode_utf8()
                .is_ok_and(|s| safe(&s) && !s.contains('%'))
    })
}

fn segment(text: &str) -> bool {
    !text.is_empty()
        && !text.starts_with('.')
        && text != "node_modules"
        && text
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"-_.".contains(&c))
}

/// Validate every relative URL before the host fetches any of them.
///
/// # Errors
/// Refuses duplicate names, unsafe paths, empty versions or ambiguous
/// entry points. Paths use literal portable ASCII segments.
pub fn parse(text: &str) -> Result<Vec<Entry>, Invalid> {
    parse_with(text, Discovery::Strict)
}

/// In native mode a missing version is allowed. Require a single manifest
/// in both modes. Companion files may use nested UTF-8 paths and encoded
/// spaces under the same reviewed origin.
///
/// # Errors
/// Refuses ambiguous names, empty published versions, encoded traversal,
/// excessive indexes and unsafe or duplicate paths.
pub fn parse_with(text: &str, mode: Discovery) -> Result<Vec<Entry>, Invalid> {
    if text.len() as u64 > storage::LIMIT {
        return Err(Invalid);
    }
    let index: Index = serde_json::from_str(text).map_err(|_| Invalid)?;
    let mut names = BTreeSet::new();
    for entry in &index.skills {
        if !segment(&entry.name)
            || !names.insert(&entry.name)
            || (mode == Discovery::Strict && entry.version.is_empty())
        {
            return Err(Invalid);
        }
        let mut files = BTreeSet::new();
        let mut roots = 0;
        let flat = format!("{}.md", entry.name);
        for file in &entry.files {
            if !relative(file, mode)
                || !files.insert(percent_encoding::percent_decode_str(file).collect::<Vec<_>>())
            {
                return Err(Invalid);
            }
            if file == "SKILL.md" || file == &flat {
                roots += 1;
            }
        }
        if roots != 1 {
            return Err(Invalid);
        }
    }
    Ok(index.skills.into_iter().map(Entry).collect())
}

impl Entry {
    #[must_use]
    pub fn name(&self) -> &str {
        &self.0.name
    }

    #[must_use]
    pub fn version(&self) -> &str {
        &self.0.version
    }

    /// Only an explicit publisher version is a stable cache key.
    #[must_use]
    pub fn published_version(&self) -> Option<&str> {
        (!self.version().is_empty()).then_some(self.version())
    }

    pub fn files(&self) -> impl Iterator<Item = &str> {
        self.0.files.iter().map(String::as_str)
    }

    /// Check the source and selected version before calling this function.
    /// Fetch into an unpublished bundle so failures cannot publish a partial
    /// update. The callback must enforce the supplied remaining byte limit.
    ///
    /// # Errors
    /// Refuses any failed or oversized response or invalid Markdown entry.
    pub fn fetch(
        &self,
        mut get: impl FnMut(&str, u64) -> Result<Vec<u8>, Invalid>,
    ) -> Result<BTreeMap<String, Vec<u8>>, Invalid> {
        let mut result = BTreeMap::new();
        let mut remaining = storage::LIMIT;
        let flat = format!("{}.md", self.0.name);
        for path in &self.0.files {
            let bytes = get(&format!("{}/{path}", self.0.name), remaining)?;
            remaining = remaining.checked_sub(bytes.len() as u64).ok_or(Invalid)?;
            if path == "SKILL.md" || path == &flat {
                let (fields, _) = frontmatter(std::str::from_utf8(&bytes).map_err(|_| Invalid)?)?;
                if !fields.is_object() {
                    return Err(Invalid);
                }
            }
            result.insert(path.clone(), bytes);
        }
        Ok(result)
    }
}
