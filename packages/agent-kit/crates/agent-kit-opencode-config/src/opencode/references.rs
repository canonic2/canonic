//! Local and remote directory references. Resolution identifies a proposed
//! root only. Authorize the real path and every read or edit separately.
use super::{config::Settings, definitions::Invalid, policy::Source};
use serde_json::{Value, json};
use std::path::{Component, Path, PathBuf};
pub mod cache;
mod remote;
pub use remote::Remote;

pub struct Reference<'a> {
    pub name: &'a str,
    pub description: Option<&'a str>,
    pub hidden: bool,
    pub source: Directory,
}

pub enum Directory {
    Local(PathBuf),
    Git(Remote),
}

fn text(value: &Value) -> Result<&str, Invalid> {
    value
        .as_str()
        .filter(|s| !s.trim().is_empty() && !s.chars().any(char::is_control))
        .ok_or(Invalid)
}

fn local(value: &str, base: &Path, home: Option<&Path>) -> Result<Directory, Invalid> {
    let path = if value == "~" {
        home.ok_or(Invalid)?.to_owned()
    } else if let Some(relative) = value.strip_prefix("~/") {
        let root = home.ok_or(Invalid)?;
        if Path::new(relative).has_root() {
            return Err(Invalid);
        }
        root.join(relative)
    } else {
        base.join(value)
    };
    if !path.is_absolute() {
        return Err(Invalid);
    }
    Ok(Directory::Local(path))
}

impl<'a> Reference<'a> {
    /// Parse one entry. Base is the declaring configuration directory.
    /// Use a host resolver to canonicalize the path before granting access.
    ///
    /// # Errors
    /// Refuses ambiguous aliases, conflicting source fields and unsafe
    /// branch or repository syntax.
    pub fn parse(
        name: &'a str,
        entry: &'a Value,
        base: &Path,
        home: Option<&Path>,
    ) -> Result<Self, Invalid> {
        if name.is_empty()
            || name.contains(['/', '\\', '`', ','])
            || name.chars().any(|c| c.is_whitespace() || c.is_control())
        {
            return Err(Invalid);
        }
        let hidden = entry
            .get("hidden")
            .map(|v| v.as_bool().ok_or(Invalid))
            .transpose()?
            .unwrap_or(false);
        let description = entry.get("description").map(text).transpose()?;
        let source = if entry.is_string() {
            let spec = text(entry)?;
            if spec.starts_with(['.', '/', '~']) || Path::new(spec).is_absolute() {
                local(spec, base, home)?
            } else {
                Directory::Git(Remote::parse(spec, None)?)
            }
        } else {
            let fields = entry.as_object().ok_or(Invalid)?;
            if fields.keys().any(|k| {
                !matches!(
                    k.as_str(),
                    "path" | "repository" | "branch" | "description" | "hidden"
                )
            }) {
                return Err(Invalid);
            }
            match (
                fields.get("path"),
                fields.get("repository"),
                fields.get("branch"),
            ) {
                (Some(value), None, None) => local(text(value)?, base, home)?,
                (None, Some(value), branch) => {
                    Directory::Git(Remote::parse(text(value)?, branch.map(text).transpose()?)?)
                }
                _ => return Err(Invalid),
            }
        };
        Ok(Self {
            name,
            description,
            hidden,
            source,
        })
    }

    /// Produce the native reference record with a host-confirmed root.
    /// Hidden controls discovery only. Descriptions remain available.
    ///
    /// # Errors
    /// Rejects a path that is not absolute or contains parent components.
    pub fn record(&self, root: &Path) -> Result<Value, Invalid> {
        if !root.is_absolute()
            || root.to_str().is_none()
            || root.components().any(|c| c == Component::ParentDir)
        {
            return Err(Invalid);
        }
        let source = match &self.source {
            Directory::Local(_) => json!({"type":"local","path":root}),
            Directory::Git(remote) => remote.source(),
        };
        let mut info = json!({"name":self.name,"path":root,"hidden":self.hidden,"source":source});
        if let Some(description) = self.description {
            info["description"] = description.into();
        }
        Ok(info)
    }

    /// Attach an authorized, nonrecursive listing by root alias. The
    /// supplied host callback owns permission checks and filtering.
    ///
    /// # Errors
    /// Refuses duplicate, nested, invalid or oversized entries.
    pub fn attach(
        &self,
        read: impl FnOnce(&Self) -> Result<Vec<String>, Invalid>,
    ) -> Result<Vec<String>, Invalid> {
        let mut entries = read(self)?;
        let mut limit = crate::storage::LIMIT;
        entries.sort();
        for name in &entries {
            if matches!(name.as_str(), "" | "." | "..")
                || name.contains(['/', '\\'])
                || name.chars().any(char::is_control)
            {
                return Err(Invalid);
            }
            limit = limit.checked_sub(name.len() as u64 + 1).ok_or(Invalid)?;
        }
        if entries.windows(2).any(|w| w[0] == w[1]) {
            return Err(Invalid);
        }
        Ok(entries)
    }
}

impl Settings {
    /// Resolve each declaration independently. A bad reference does not
    /// prevent unrelated declarations from being inspected.
    pub fn references<'a>(
        &'a self,
        home: Option<&'a Path>,
        mut base: impl FnMut(Source) -> Result<PathBuf, Invalid> + 'a,
    ) -> impl Iterator<Item = (&'a str, Result<Reference<'a>, Invalid>)> + 'a {
        self.reference_entries().map(move |(source, name, value)| {
            let result = base(source).and_then(|root| Reference::parse(name, value, &root, home));
            (name, result)
        })
    }
}
