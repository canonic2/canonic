//! Parse package requests for a host-supplied resolver. The resolver
//! checks distribution tags, Git ownership and resolved package contents. These
//! values are data, never shell fragments or authorization.
use super::{Invalid, exports::relative, valid};
use crate::opencode::references::Remote;
use semver::Version;
use std::time::Duration;

mod range;
pub use range::Range;

/// Optional native refresh behavior, independent of activation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Updates {
    Pinned,
    Manual,
    Automatic,
}

impl Updates {
    /// Supply no elapsed duration at startup. The host owns the clock.
    #[must_use]
    pub fn due(self, elapsed: Option<Duration>) -> bool {
        self == Self::Automatic && elapsed.is_none_or(|age| age >= Duration::from_hours(24))
    }
}

/// Classify the exact ref against the selected repository. Refuse
/// ambiguous names before selecting a branch.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reference {
    Branch,
    Tag,
}

pub enum Target<'a> {
    Npm {
        name: &'a str,
        selector: Option<&'a str>,
    },
    Git {
        repository: Remote,
        directory: Option<&'a str>,
    },
    GitRange {
        repository: Remote,
        directory: Option<&'a str>,
        selector: &'a str,
    },
}

pub(super) fn component(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with(['.', '-', '_'])
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-~".contains(&b))
}

fn npm(raw: &str) -> Result<Target<'_>, Invalid> {
    let offset = usize::from(raw.starts_with('@'));
    let (name, selector) = raw[offset..].find('@').map_or((raw, None), |at| {
        let (name, suffix) = raw.split_at(offset + at);
        (name, suffix.strip_prefix('@'))
    });
    let valid_name = match name.strip_prefix('@') {
        Some(part) => part
            .split_once('/')
            .is_some_and(|(scope, pkg)| component(scope) && component(pkg)),
        None => component(name),
    };
    if !valid_name
        || name.len() > 214
        || selector.is_some_and(|s| {
            !valid(s)
                || s.contains([':', '/', '@', '#', '\\'])
                || !s
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"~^>=<.|*+ -_".contains(&b))
        })
    {
        return Err(Invalid);
    }
    Ok(Target::Npm { name, selector })
}

fn repository(raw: &str, revision: Option<&str>) -> Result<Remote, Invalid> {
    let raw = raw.strip_prefix("git+").unwrap_or(raw);
    for (prefix, host) in [
        ("github:", "github.com"),
        ("gitlab:", "gitlab.com"),
        ("bitbucket:", "bitbucket.org"),
    ] {
        if let Some(path) = raw.strip_prefix(prefix) {
            if !path.contains('/') || !relative(path) {
                return Err(Invalid);
            }
            return Remote::parse(&format!("https://{host}/{path}"), revision);
        }
    }
    if raw.starts_with("git@") || raw.starts_with("ssh://") || raw.starts_with("https://") {
        return Remote::parse(raw, revision);
    }
    let (owner, repo) = raw.split_once('/').ok_or(Invalid)?;
    if !component(owner) || !component(repo) {
        return Err(Invalid);
    }
    Remote::parse(&format!("https://github.com/{raw}"), revision)
}

pub(super) fn commit(raw: &str) -> bool {
    matches!(raw.len(), 40 | 64) && raw.bytes().all(|b| b.is_ascii_hexdigit())
}

pub(super) fn exact(raw: &str) -> Option<Version> {
    Version::parse(raw.strip_prefix('v').unwrap_or(raw)).ok()
}

impl<'a> Target<'a> {
    /// Parse an explicitly named Git dependency, retaining both its
    /// installation name and source for policy and manifest checks.
    ///
    /// # Errors
    /// Requires a bare package name and a Git HTTPS or SSH URL.
    pub fn named_git(raw: &'a str) -> Result<(&'a str, Self), Invalid> {
        if raw.len() > 8192 {
            return Err(Invalid);
        }
        let (name, _) = raw.split_once("@git+").ok_or(Invalid)?;
        if !matches!(npm(name)?, Self::Npm { selector: None, .. }) {
            return Err(Invalid);
        }
        let source = &raw[name.len() + 1..];
        if !source.starts_with("git+https://") && !source.starts_with("git+ssh://") {
            return Err(Invalid);
        }
        Ok((name, Self::parse(source)?))
    }

    /// Parse a remote package target. Use local discovery for directories.
    ///
    /// # Errors
    /// Rejects local targets, archive URLs, package aliases, credentials
    /// and invalid package or subdirectory syntax.
    pub fn parse(raw: &'a str) -> Result<Self, Invalid> {
        if !valid(raw)
            || raw.len() > 8192
            || raw.starts_with(['-', '.', '/', '~'])
            || raw.contains('\\')
        {
            return Err(Invalid);
        }
        let (spec, fragment) = raw
            .split_once('#')
            .map_or((raw, None), |(url, part)| (url, Some(part)));
        let archive = spec
            .split('?')
            .next()
            .unwrap_or_default()
            .to_ascii_lowercase();
        if [".tgz", ".tar", ".tar.gz", ".zip"]
            .iter()
            .any(|ext| archive.ends_with(ext))
        {
            return Err(Invalid);
        }
        if spec.starts_with('@') || !spec.contains(['/', ':']) {
            return npm(raw);
        }
        let (revision, directory) = match fragment {
            Some(fragment) => match fragment.split_once("::path:") {
                Some((revision, path)) if relative(path) => {
                    ((!revision.is_empty()).then_some(revision), Some(path))
                }
                Some(_) => return Err(Invalid),
                None => (Some(fragment), None),
            },
            None => (None, None),
        };
        if let Some(selector) = revision.and_then(|s| s.strip_prefix("semver:")) {
            Range::parse(selector)?;
            return Ok(Self::GitRange {
                repository: repository(spec, None)?,
                directory,
                selector,
            });
        }
        Ok(Self::Git {
            repository: repository(spec, revision)?,
            directory,
        })
    }

    #[must_use]
    pub fn pinned(&self) -> bool {
        match self {
            Self::Npm { selector, .. } => selector.is_some_and(|s| exact(s).is_some()),
            Self::Git { repository, .. } => repository.branch().is_some_and(commit),
            Self::GitRange { .. } => false,
        }
    }

    /// Select the documented update cadence without checking a registry.
    /// Resolve named Git refs explicitly. A bare repository, package or
    /// non-latest distribution tag stays installed until a manual update.
    ///
    /// # Errors
    /// Rejects unresolved Git references and unsupported range syntax.
    pub fn updates(
        &self,
        classify: impl FnOnce(&Remote) -> Result<Reference, Invalid>,
    ) -> Result<Updates, Invalid> {
        if self.pinned() {
            return Ok(Updates::Pinned);
        }
        Ok(match self {
            Self::Npm { selector: None, .. } => Updates::Manual,
            Self::Npm {
                selector: Some(selector),
                ..
            } => {
                if *selector == "latest" || Range::parse(selector).is_ok() {
                    Updates::Automatic
                } else if component(selector) {
                    Updates::Manual
                } else {
                    return Err(Invalid);
                }
            }
            Self::Git { repository, .. } => {
                if repository.branch().is_some() && classify(repository)? == Reference::Branch {
                    Updates::Automatic
                } else {
                    Updates::Manual
                }
            }
            Self::GitRange { .. } => Updates::Automatic,
        })
    }
}
