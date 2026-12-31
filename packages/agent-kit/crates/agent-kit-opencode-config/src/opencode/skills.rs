//! Explicit skill discovery and loading. The catalog advertises metadata
//! only. A successful read does not modify a conversation or run scripts.
use super::{
    approval::{Check, Context},
    definitions::{Effect, Invalid, Resource, frontmatter, valid_id},
    policy::Action,
};
use crate::storage;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

pub mod catalog;
mod directory;
mod sources;
pub use directory::{Directory, Mention, Source};
pub use sources::{Location, configured};
#[cfg(feature = "relay")]
pub mod mcp;

/// How to treat a configured skill directory or HTTP source.
#[derive(Default, Clone, Copy, PartialEq, Eq)]
pub enum Discovery {
    /// Reject malformed metadata, duplicate IDs and unversioned catalogs.
    #[default]
    Strict,
    /// Recognize a root manifest and native invocation flags, skip
    /// malformed local Markdown and allow unversioned HTTP entries.
    OpenCode,
}

/// Compute the compatibility search order inside a reviewed directory boundary.
/// Supply optional built-ins before these roots and configured sources after.
pub fn roots<'a>(
    home: &Path,
    global: &Path,
    ancestors: impl IntoIterator<Item = &'a Path>,
) -> Vec<PathBuf> {
    let paths: Vec<_> = ancestors.into_iter().collect();
    let mut roots = Vec::new();
    for name in [".claude/skills", ".agents/skills"] {
        roots.push(home.join(name));
        roots.extend(paths.iter().map(|p| p.join(name)));
    }
    roots.push(global.join("skills"));
    roots.extend(paths.iter().map(|p| p.join(".opencode/skills")));
    roots
}

/// This is the only information exported by discovery to a model.
#[derive(Clone, serde::Serialize)]
pub struct Summary {
    pub id: String,
    pub name: String,
    pub description: String,
}

struct Entry {
    summary: Summary,
    path: PathBuf,
    directory: bool,
    advertised: bool,
    digest: [u8; 32],
}

#[derive(Default)]
pub struct Index {
    entries: BTreeMap<String, Entry>,
}

pub struct Document {
    pub body: String,
    pub base: PathBuf,
    pub files: Vec<PathBuf>,
}

fn eligible(name: &str) -> bool {
    !name.starts_with('.') && name != "node_modules"
}

fn entries(path: &Path, budget: &mut usize) -> Result<Vec<(String, bool)>, Invalid> {
    let mut found = Vec::new();
    for item in std::fs::read_dir(path).map_err(|_| Invalid)? {
        *budget = budget.checked_sub(1).ok_or(Invalid)?;
        let item = item.map_err(|_| Invalid)?;
        let name = item.file_name().into_string().map_err(|_| Invalid)?;
        let kind = item.file_type().map_err(|_| Invalid)?;
        if eligible(&name) && (kind.is_file() || kind.is_dir()) {
            found.push((name, kind.is_dir()));
        }
    }
    found.sort_unstable();
    Ok(found)
}

fn sample(
    dir: &Path,
    base: &Path,
    depth: usize,
    budget: &mut usize,
    found: &mut Vec<PathBuf>,
) -> Result<(), Invalid> {
    for (name, directory) in entries(dir, budget)? {
        if found.len() >= 10 {
            break;
        }
        let file = dir.join(&name);
        if directory {
            if depth < 6 {
                sample(&file, base, depth + 1, budget, found)?;
            }
        } else if name != "SKILL.md" {
            found.push(file.strip_prefix(base).map_err(|_| Invalid)?.to_owned());
        }
    }
    Ok(())
}

fn field<'a>(fields: &'a Value, key: &str, default: &'a str) -> Result<&'a str, Invalid> {
    fields
        .get(key)
        .map_or(Ok(default), |value| value.as_str().ok_or(Invalid))
}

fn boolean(value: &Value, mode: Discovery) -> Result<Option<bool>, Invalid> {
    if mode == Discovery::OpenCode {
        return Ok(match value {
            Value::Bool(flag) => Some(*flag),
            Value::Number(n) => match n.as_f64() {
                Some(1.0) => Some(true),
                Some(0.0) => Some(false),
                _ => None,
            },
            Value::String(text) => match text.trim().to_ascii_lowercase().as_str() {
                "1" | "on" | "yes" | "true" => Some(true),
                "0" | "off" | "no" | "false" => Some(false),
                _ => None,
            },
            _ => None,
        });
    }
    match value {
        Value::Bool(v) => Ok(Some(*v)),
        Value::String(s) => s.parse().map(Some).map_err(|_| Invalid),
        _ => Err(Invalid),
    }
}

fn metadata(id: &str, fields: &Value, mode: Discovery) -> Result<(Summary, bool), Invalid> {
    if !fields.is_object() {
        return Err(Invalid);
    }
    let summary = Summary {
        id: id.into(),
        name: field(fields, "name", id)?.into(),
        description: field(fields, "description", "")?.into(),
    };
    let flag = |value: Option<&Value>| {
        value
            .map(|v| boolean(v, mode))
            .transpose()
            .map(Option::flatten)
    };
    let advertised = match flag(fields["metadata"].get("opencode/autoinvoke"))? {
        Some(value) => value,
        None => !flag(fields.get("disable-model-invocation"))?.unwrap_or(false),
    };
    Ok((summary, advertised))
}

impl Index {
    /// Index absolute, trusted roots from lowest to highest priority.
    /// Missing roots are optional. A later entry replaces an earlier ID.
    ///
    /// # Errors
    /// Refuses ambiguous same-root IDs, malformed files and excess work.
    pub fn scan(roots: &[PathBuf]) -> Result<Self, Invalid> {
        Self::scan_with(roots, Discovery::Strict)
    }

    /// Build an ordered index from trusted roots. In native mode the
    /// lexically last path wins a same-root conflict. Neither mode follows
    /// symbolic links or permits reads outside the reviewed roots.
    ///
    /// # Errors
    /// Rejects invalid roots, denied access, excessive work and, in
    /// strict mode, duplicate IDs and malformed manifests.
    pub fn scan_with(roots: &[PathBuf], mode: Discovery) -> Result<Self, Invalid> {
        let mut index = Self::default();
        let mut budget = 16384;
        for root in roots {
            if !root.is_absolute()
                || root
                    .components()
                    .any(|c| c == std::path::Component::ParentDir)
            {
                return Err(Invalid);
            }
            storage::safe(root).map_err(|_| Invalid)?;
            if !root.try_exists().map_err(|_| Invalid)? {
                continue;
            }
            let mut layer = Self::default();
            layer.visit(root, 0, &mut budget, mode)?;
            index.entries.append(&mut layer.entries);
        }
        Ok(index)
    }

    fn visit(
        &mut self,
        path: &Path,
        depth: usize,
        budget: &mut usize,
        mode: Discovery,
    ) -> Result<(), Invalid> {
        let list = entries(path, budget)?;
        if (depth != 0 || mode == Discovery::OpenCode)
            && list.iter().any(|(name, dir)| !dir && name == "SKILL.md")
        {
            let id = path.file_name().and_then(|s| s.to_str()).ok_or(Invalid)?;
            return self.read(id, path.join("SKILL.md"), true, mode);
        }
        for (name, dir) in list {
            if dir {
                if depth < 6 {
                    self.visit(&path.join(name), depth + 1, budget, mode)?;
                }
            } else if depth == 0
                && let Some(id) = name.strip_suffix(".md")
            {
                self.read(id, path.join(&name), false, mode)?;
            }
        }
        Ok(())
    }

    fn read(
        &mut self,
        id: &str,
        path: PathBuf,
        directory: bool,
        mode: Discovery,
    ) -> Result<(), Invalid> {
        valid_id(id)?;
        let text = storage::read(&path).map_err(|_| Invalid)?.ok_or(Invalid)?;
        let parsed = frontmatter(&text).and_then(|(fields, _)| metadata(id, &fields, mode));
        let (summary, advertised) = if mode == Discovery::OpenCode {
            let Ok(parsed) = parsed else {
                return Ok(());
            };
            // Compare complete filenames, including separators. Path's
            // component order differs for "x.md" and "x/SKILL.md".
            if text.is_empty()
                || self.entries.get(id).is_some_and(|old| {
                    old.path
                        .to_string_lossy()
                        .encode_utf16()
                        .cmp(path.to_string_lossy().encode_utf16())
                        .is_gt()
                })
            {
                return Ok(());
            }
            parsed
        } else {
            parsed?
        };
        let entry = Entry {
            summary,
            path,
            directory,
            advertised,
            digest: Sha256::digest(text).into(),
        };
        if self.entries.insert(id.into(), entry).is_some() && mode == Discovery::Strict {
            return Err(Invalid);
        }
        Ok(())
    }

    /// # Errors
    /// Propagates permission check failures. Hidden entries can still be
    /// selected explicitly by ID if the current policy permits them.
    pub fn advertised(&self, context: &Context<'_>, agent: &str) -> Result<Vec<&Summary>, Invalid> {
        let mut result = Vec::new();
        for entry in self.entries.values() {
            if entry.advertised
                && !entry.summary.description.trim().is_empty()
                && decision(context, agent, &entry.summary.id)? != Effect::Deny
            {
                result.push(&entry.summary);
            }
        }
        Ok(result)
    }

    /// Reread the exact approved version and return its body plus at most
    /// ten relative supporting file names. Re-index after a content change.
    ///
    /// # Errors
    /// Refuses denied, missing or changed entries and invalid metadata.
    pub fn load(
        &self,
        id: &str,
        context: &Context<'_>,
        agent: &str,
        approve: impl FnOnce(&Summary) -> bool,
    ) -> Result<Document, Invalid> {
        let entry = self.entries.get(id).ok_or(Invalid)?;
        match decision(context, agent, id)? {
            Effect::Deny => return Err(Invalid),
            Effect::Ask if !approve(&entry.summary) => return Err(Invalid),
            _ => {}
        }
        let text = storage::read(&entry.path)
            .map_err(|_| Invalid)?
            .ok_or(Invalid)?;
        if entry.digest != <[u8; 32]>::from(Sha256::digest(&text)) {
            return Err(Invalid);
        }
        let base = entry.path.parent().ok_or(Invalid)?.to_owned();
        let mut files = Vec::new();
        if entry.directory {
            let mut budget = 16384;
            sample(&base, &base, 0, &mut budget, &mut files)?;
        }
        let (_, body) = frontmatter(&text)?;
        Ok(Document {
            body: body.trim().into(),
            base,
            files,
        })
    }
}

/// # Errors
/// Rejects invalid agent or skill policy input.
pub fn decision(context: &Context<'_>, agent: &str, id: &str) -> Result<Effect, Invalid> {
    if context.settings.policies().blocked(Action::Skill, id) {
        return Ok(Effect::Deny);
    }
    context.decision(
        agent,
        Check {
            action: "skill",
            resource: Resource::Literal(id),
            remember: Some(id),
        },
    )
}
