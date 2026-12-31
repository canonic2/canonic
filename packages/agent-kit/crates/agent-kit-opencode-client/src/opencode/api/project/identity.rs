//! Canonical Git origins and directory IDs for matching server projects.
use ring::digest::{SHA1_FOR_LEGACY_USE_ONLY, digest};
use std::fmt::Write;
use url::Url;

// Project IDs are lookup keys. They establish no authority.
fn key(namespace: &str, value: &str) -> String {
    storage_key(&format!("{namespace}:{value}"))
}

fn storage_key(material: &str) -> String {
    let hash = digest(&SHA1_FOR_LEGACY_USE_ONLY, material.as_bytes());
    let mut result = String::with_capacity(40);
    for byte in hash.as_ref() {
        let _ = write!(result, "{byte:02x}");
    }
    result
}

/// Hash the exact canonical path supplied by the owning machine.
#[must_use]
pub fn directory(path: &str) -> String {
    key("directory", path)
}

pub(super) fn commit(value: &str) -> bool {
    matches!(value.len(), 40 | 64) && value.bytes().all(|b| b.is_ascii_hexdigit())
}

fn clean(value: &str) -> Option<&str> {
    let text = value.trim();
    (!text.is_empty() && !text.chars().any(char::is_control)).then_some(text)
}

/// No credentials, query or fragment from a URL are retained.
pub struct Remote {
    normalized: String,
    userless: bool,
}

fn repository(path: &str, fold: bool) -> &str {
    let raw = path.trim_start_matches('/');
    let name = raw.strip_suffix('/').unwrap_or(raw);
    let suffix = name.len().saturating_sub(4);
    let base = if name.get(suffix..).is_some_and(|s| {
        if fold {
            s.eq_ignore_ascii_case(".git")
        } else {
            s == ".git"
        }
    }) {
        &name[..suffix]
    } else {
        name
    };
    base.trim_end_matches('/')
}

impl Remote {
    /// Parse a network URL or an SCP-style origin without accessing it.
    /// Reject local paths, file URLs, missing names and control characters.
    #[must_use]
    pub fn parse(origin: &str) -> Option<Self> {
        let value = clean(origin)?;
        if value.contains("://") {
            let url = Url::parse(value).ok()?;
            if url.scheme() == "file" {
                return None;
            }
            return Self::parts(url.host_str()?, url.path(), false);
        }
        let (authority, path) = value.split_once(':')?;
        if authority.eq_ignore_ascii_case("file")
            || (authority.len() == 1
                && authority.as_bytes()[0].is_ascii_alphabetic()
                && path.starts_with(['/', '\\']))
            || authority.contains(['/', '\\'])
        {
            return None;
        }
        let (host, userless) = match authority.split_once('@') {
            Some((user, host)) if !user.is_empty() && !host.contains('@') => (host, false),
            Some(_) => return None,
            None => (authority, true),
        };
        Self::parts(host, path, userless)
    }

    fn parts(host: &str, path: &str, userless: bool) -> Option<Self> {
        let host = host.to_lowercase();
        let fold = matches!(
            host.as_str(),
            "github.com"
                | "gitlab.com"
                | "bitbucket.org"
                | "dev.azure.com"
                | "ssh.dev.azure.com"
                | "vs-ssh.visualstudio.com"
        );
        let name = repository(path, fold);
        if host.is_empty() || name.is_empty() {
            return None;
        }
        let normalized = if fold {
            format!("{host}/{}", name.to_lowercase())
        } else {
            format!("{host}/{name}")
        };
        Some(Self {
            normalized,
            userless,
        })
    }

    #[must_use]
    pub fn normalized(&self) -> &str {
        &self.normalized
    }

    #[must_use]
    pub fn id(&self) -> String {
        key("git-remote", &self.normalized)
    }

    #[must_use]
    pub fn userless_scp(&self) -> bool {
        self.userless
    }
}
