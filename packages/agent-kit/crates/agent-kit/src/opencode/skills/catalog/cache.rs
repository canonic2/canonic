//! An in-memory HTTP catalog for one host-approved origin and authority.
use super::{Discovery, Entry, Invalid, frontmatter, parse_with, storage};
use crate::opencode::{
    approval::Context,
    definitions::Effect,
    skills::{Summary, decision, metadata},
};
use std::{collections::BTreeMap, sync::Arc};
use url::Url;

struct Bundle {
    mode: Discovery,
    summary: Summary,
    advertised: bool,
    version: String,
    files: BTreeMap<String, Vec<u8>>,
    entry: String,
    size: u64,
}

/// Hold a separate cache for each authenticated source. Retire it on
/// authority changes. Failed refreshes never publish partial bundles.
pub struct Cache {
    base: Url,
    bundles: BTreeMap<String, Arc<Bundle>>,
}

/// A read lease pins the reviewed bundle. File paths are relative to
/// the skill directory. No scripts execute and no files are persisted.
pub struct Loaded<'a> {
    pub body: &'a str,
    /// Empty only when the caller allowed an unversioned bundle.
    pub version: &'a str,
    pub sample: Vec<&'a str>,
    files: &'a BTreeMap<String, Vec<u8>>,
}

impl Loaded<'_> {
    #[must_use]
    pub fn file(&self, name: &str) -> Option<&[u8]> {
        self.files.get(name).map(Vec::as_slice)
    }
}

/// File reuse during an explicit index refresh.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Reuse {
    /// Fetch every file, including published versions.
    Never,
    /// Reuse matching explicit versions only.
    Published,
    /// Also retain files in unversioned bundles until forced to refresh.
    OpenCode,
}

/// A private request for a single approved catalog. The host can use
/// source identity, path and published version for its own verified cache.
pub enum Request<'a> {
    Index,
    File {
        skill: &'a str,
        version: Option<&'a str>,
        path: &'a str,
    },
}

pub(in crate::opencode::skills) fn base(address: &str) -> Result<Url, Invalid> {
    if address.contains('\\') || address.chars().any(char::is_whitespace) {
        return Err(Invalid);
    }
    let mut base = Url::parse(address).map_err(|_| Invalid)?;
    if !matches!(base.scheme(), "http" | "https")
        || base.host_str().is_none()
        || !base.username().is_empty()
        || base.password().is_some()
        || base.query().is_some()
        || base.fragment().is_some()
    {
        return Err(Invalid);
    }
    if !base.path().ends_with('/') {
        base.path_segments_mut().map_err(|()| Invalid)?.push("");
    }
    Ok(base)
}

impl Cache {
    /// # Errors
    /// Requires a reviewed HTTP(S) base without credentials, query or fragment.
    pub fn new(address: &str) -> Result<Self, Invalid> {
        Ok(Self {
            base: base(address)?,
            bundles: BTreeMap::new(),
        })
    }

    /// Revalidate the index and acquire new versions. The host must bound
    /// response bytes and refuse redirects outside the approved source.
    /// The budget covers all bundles in the new snapshot, including hits.
    ///
    /// # Errors
    /// Refuses an incomplete download, changed membership without a new
    /// version, invalid metadata or an excessive snapshot.
    pub fn refresh(
        &mut self,
        budget: u64,
        mut get: impl FnMut(&Url, u64) -> Result<Vec<u8>, Invalid>,
    ) -> Result<(), Invalid> {
        self.refresh_with(
            Discovery::Strict,
            Reuse::Published,
            budget,
            |url, left, _| get(url, left),
        )
    }

    /// Revalidate a complete catalog, preserving the last successful
    /// generation on failure. Reuse only the current authority's files.
    /// The native mode admits unversioned entries and downloads new
    /// companions without retaining names removed from the index.
    ///
    /// # Errors
    /// Refuses invalid paths, incomplete downloads, excess bytes and
    /// invalid metadata. The host enforces authority and redirect policy.
    pub fn refresh_with(
        &mut self,
        mode: Discovery,
        reuse: Reuse,
        mut budget: u64,
        mut get: impl FnMut(&Url, u64, Request<'_>) -> Result<Vec<u8>, Invalid>,
    ) -> Result<(), Invalid> {
        let index = self.base.join("index.json").map_err(|_| Invalid)?;
        let bytes = get(&index, storage::LIMIT, Request::Index)?;
        let entries = parse_with(std::str::from_utf8(&bytes).map_err(|_| Invalid)?, mode)?;
        let mut next = BTreeMap::new();
        for entry in entries {
            let name = entry.name().to_owned();
            let old = self
                .bundles
                .get(&name)
                .filter(|b| b.mode == mode && b.version == entry.version());
            let same = old.is_some_and(|b| {
                b.files.len() == entry.0.files.len()
                    && entry.files().all(|file| b.files.contains_key(file))
            });
            if old.is_some() && !same && mode == Discovery::Strict {
                return Err(Invalid);
            }
            let retained = old.filter(|_| match reuse {
                Reuse::Never => false,
                Reuse::Published => entry.published_version().is_some(),
                Reuse::OpenCode => true,
            });
            let bundle = if let Some(found) = retained.filter(|_| same) {
                Arc::clone(found)
            } else {
                let mut left = budget;
                let files = entry.fetch(|path, remaining| {
                    let file = path.split_once('/').ok_or(Invalid)?.1;
                    let url = self.base.join(path).map_err(|_| Invalid)?;
                    if url.origin() != self.base.origin()
                        || !url.path().starts_with(self.base.path())
                        || url.query().is_some()
                        || url.fragment().is_some()
                    {
                        return Err(Invalid);
                    }
                    let bytes = if let Some(saved) = retained.and_then(|b| b.files.get(file)) {
                        saved.clone()
                    } else {
                        get(
                            &url,
                            left.min(remaining),
                            Request::File {
                                skill: entry.name(),
                                version: entry.published_version(),
                                path: file,
                            },
                        )?
                    };
                    left = left.checked_sub(bytes.len() as u64).ok_or(Invalid)?;
                    Ok(bytes)
                })?;
                Arc::new(Bundle::new(entry, files, budget - left, mode)?)
            };
            budget = budget.checked_sub(bundle.size).ok_or(Invalid)?;
            next.insert(name, bundle);
        }
        self.bundles = next;
        Ok(())
    }

    pub(in crate::opencode::skills) fn listings(&self) -> impl Iterator<Item = (&Summary, bool)> {
        self.bundles.values().map(|b| (&b.summary, b.advertised))
    }

    /// # Errors
    /// Checks current policy before disclosing Markdown or companion files.
    /// Rejects unknown IDs, denied requests and invalid documents.
    pub fn load(
        &self,
        id: &str,
        context: &Context<'_>,
        agent: &str,
        approve: impl FnOnce(&Summary, &str) -> bool,
    ) -> Result<Loaded<'_>, Invalid> {
        let bundle = self.bundles.get(id).ok_or(Invalid)?;
        match decision(context, agent, id)? {
            Effect::Deny => return Err(Invalid),
            Effect::Ask if !approve(&bundle.summary, &bundle.version) => return Err(Invalid),
            _ => {}
        }
        let (_, body) = frontmatter(markdown(&bundle.files, &bundle.entry)?)?;
        let sample = if bundle.entry == "SKILL.md" {
            bundle
                .files
                .keys()
                .map(String::as_str)
                .filter(|p| *p != "SKILL.md")
                .take(10)
                .collect()
        } else {
            Vec::new()
        };
        Ok(Loaded {
            body: body.trim(),
            version: &bundle.version,
            sample,
            files: &bundle.files,
        })
    }
}

fn markdown<'a>(files: &'a BTreeMap<String, Vec<u8>>, path: &str) -> Result<&'a str, Invalid> {
    std::str::from_utf8(files.get(path).ok_or(Invalid)?).map_err(|_| Invalid)
}

impl Bundle {
    fn new(
        entry: Entry,
        files: BTreeMap<String, Vec<u8>>,
        size: u64,
        mode: Discovery,
    ) -> Result<Self, Invalid> {
        let path = if files.contains_key("SKILL.md") {
            "SKILL.md".to_owned()
        } else {
            format!("{}.md", entry.name())
        };
        let (fields, _) = frontmatter(markdown(&files, &path)?)?;
        let (summary, advertised) = metadata(entry.name(), &fields, mode)?;
        Ok(Self {
            mode,
            summary,
            advertised,
            version: entry.0.version,
            files,
            entry: path,
            size,
        })
    }
}
