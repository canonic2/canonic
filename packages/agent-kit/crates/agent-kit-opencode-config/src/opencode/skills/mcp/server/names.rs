//! Optional MCP skill names for an `OpenCode` skill directory.
use super::super::{combine, decision, storage};
use super::{Arc, Content, Context, Effect, Invalid, Manifest, Skill, Summary};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};

pub(super) struct Registration {
    pub summary: Summary,
    pub versioned: String,
}

impl Registration {
    pub(super) fn effect(
        &self,
        context: &Context<'_>,
        agent: &str,
        original: Effect,
    ) -> Result<Effect, Invalid> {
        Ok(combine(&[
            original,
            decision(context, agent, &self.summary.id)?,
            decision(context, agent, &self.versioned)?,
        ]))
    }
}

impl Manifest {
    /// `OpenCode`'s origin version for a static manifest, independent of
    /// directory aliases. The local permission identity also binds sizes.
    #[must_use]
    pub fn opencode_version(&self) -> String {
        let mut files: Vec<_> = self
            .files
            .iter()
            .map(|(uri, file)| format!("{uri} sha256:{}", file.digest))
            .collect();
        // Both ordering and frame lengths use JavaScript string units.
        files.sort_unstable_by(|a, b| a.encode_utf16().cmp(b.encode_utf16()));
        let mut hash = Sha256::new();
        for value in [&self.definition.server, &self.definition.uri]
            .into_iter()
            .chain(&files)
        {
            hash.update(value.encode_utf16().count().to_string());
            hash.update(b":");
            hash.update(value);
        }
        format!("sha256:{}", storage::hex(&hash.finalize()))
    }
}

fn label(skill: &Skill) -> String {
    skill
        .definition()
        .server
        .replace('/', "%2F")
        .replace('\\', "%5C")
}

// Keep segment boundaries distinct from literal dots within a segment.
struct Path {
    full: String,
    offsets: Vec<usize>,
}

impl Path {
    fn new(skill: &Skill) -> Self {
        let root = skill.uri().strip_suffix("/SKILL.md").unwrap_or_default();
        let path = root
            .split_once(':')
            .and_then(|(_, rest)| rest.strip_prefix("//"))
            .unwrap_or(root);
        Self {
            full: path.replace('/', "."),
            offsets: path.rmatch_indices('/').map(|(at, _)| at + 1).collect(),
        }
    }

    fn suffix(&self, width: usize) -> &str {
        &self.full[self.offsets.get(width - 1).copied().unwrap_or(0)..]
    }
}

fn distinguish(group: &[&Skill]) -> Vec<String> {
    let paths: Vec<_> = group.iter().map(|skill| Path::new(skill)).collect();
    let limit = paths
        .iter()
        .map(|path| path.offsets.len() + 1)
        .max()
        .unwrap_or(0);
    for width in 2..=limit {
        let mut seen = BTreeSet::new();
        if paths.iter().all(|path| seen.insert(path.suffix(width))) {
            return paths
                .iter()
                .map(|path| path.suffix(width).to_owned())
                .collect();
        }
    }
    paths
        .iter()
        .zip(group)
        .map(|(path, skill)| {
            let tag = storage::hex(&Sha256::digest(skill.uri())[..4]);
            format!("{}.{tag}", path.full)
        })
        .collect()
}

impl Skill {
    /// Name the effective static listing and any separately confirmed
    /// unlisted skills for an `OpenCode` directory. Generated content stays
    /// available only through the ordinary, per-read consent API.
    /// Rebuild after any change. Pass these handles to the same directory
    /// and readers as the originals. Both permission identities apply.
    ///
    /// # Errors
    /// Rejects duplicate origins, ambiguous or unsafe IDs, and attempts to
    /// rename an existing projection. Supply each reviewed server once.
    pub fn opencode<'a>(
        listed: impl IntoIterator<Item = &'a Self>,
        confirmed: impl IntoIterator<Item = &'a Self>,
    ) -> Result<Vec<Self>, Invalid> {
        let mut seen = BTreeSet::new();
        let mut groups: Vec<(String, Vec<&Self>)> = Vec::new();
        let mut positions = BTreeMap::new();
        let mut names = Vec::new();
        for (skill, explicit) in listed
            .into_iter()
            .map(|s| (s, false))
            .chain(confirmed.into_iter().map(|s| (s, true)))
        {
            let entry = skill.definition();
            if skill.registration.is_some() || !seen.insert((&entry.server, skill.uri())) {
                return Err(Invalid);
            }
            if skill.versioned().is_none() {
                continue;
            }
            if explicit {
                names.push((skill, format!("{}:{}", label(skill), Path::new(skill).full)));
                continue;
            }
            let id = format!("{}:{}", label(skill), entry.summary.name);
            let index = positions.entry(id.clone()).or_insert_with(|| {
                groups.push((id, Vec::new()));
                groups.len() - 1
            });
            groups[*index].1.push(skill);
        }
        let mut ids = BTreeSet::new();
        let mut result = Vec::new();
        for (id, group) in groups {
            if let [skill] = group.as_slice() {
                result.push(skill.register(id, &mut ids)?);
            } else {
                for (skill, suffix) in group.iter().zip(distinguish(&group)) {
                    result.push(skill.register(format!("{}:{suffix}", label(skill)), &mut ids)?);
                }
            }
        }
        for (skill, id) in names {
            result.push(skill.register(id, &mut ids)?);
        }
        Ok(result)
    }

    fn register(&self, id: String, ids: &mut BTreeSet<String>) -> Result<Self, Invalid> {
        let Content::Static(manifest) = self.content.as_ref() else {
            return Err(Invalid);
        };
        if id.contains(['/', '\\', '@', '*', '?']) || !ids.insert(id.clone()) {
            return Err(Invalid);
        }
        let registration = Registration {
            versioned: format!("{id}@{}", manifest.opencode_version()),
            summary: Summary {
                name: id.clone(),
                id,
                description: self.summary().description.clone(),
            },
        };
        Ok(Self {
            owner: Arc::clone(&self.owner),
            content: Arc::clone(&self.content),
            registration: Some(registration),
        })
    }
}
