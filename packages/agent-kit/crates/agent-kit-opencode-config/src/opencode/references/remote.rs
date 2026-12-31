use super::{Invalid, Value, json};
use crate::storage;
use percent_encoding::{NON_ALPHANUMERIC, percent_decode_str, utf8_percent_encode};
use sha2::{Digest, Sha256};
use std::path::PathBuf;
use url::Url;

/// A normalized repository identity, never a command line. Verify trust,
/// transport and credentials before acquiring any content.
pub struct Remote {
    url: String,
    host: String,
    repository: String,
    branch: Option<String>,
}

fn address(raw: &str) -> Result<Url, Invalid> {
    if raw.is_empty()
        || raw.len() > 8192
        || raw.starts_with(['-', '.', '/', '~'])
        || raw.contains(['\\', '?', '#'])
        || raw.chars().any(|c| c.is_whitespace() || c.is_control())
        || raw.split('/').any(|s| matches!(s, "." | ".."))
        || raw.to_ascii_lowercase().contains("%2e")
        || raw.to_ascii_lowercase().starts_with("file:")
    {
        return Err(Invalid);
    }
    let url = if raw.contains("://") {
        raw.to_owned()
    } else if let Some((host, repository)) = raw.split_once(':') {
        if host.len() < 2
            || host.contains('/')
            || repository.contains(':')
            || repository.starts_with('/')
            || repository.split('/').any(|p| matches!(p, "." | ".."))
        {
            return Err(Invalid);
        }
        format!("ssh://{host}/{repository}")
    } else {
        let (owner, name) = raw.split_once('/').ok_or(Invalid)?;
        if owner.contains('.') || owner == "localhost" {
            format!("https://{raw}")
        } else {
            if name.contains('/') {
                return Err(Invalid);
            }
            format!("https://github.com/{raw}")
        }
    };
    let parsed = Url::parse(&url).map_err(|_| Invalid)?;
    if parsed
        .host_str()
        .is_some_and(|host| matches!(host, "." | ".."))
    {
        return Err(Invalid);
    }
    if !matches!(parsed.scheme(), "http" | "https" | "git" | "ssh")
        || parsed.host_str().is_none()
        || parsed.password().is_some()
        || (!parsed.username().is_empty() && parsed.scheme() != "ssh")
    {
        return Err(Invalid);
    }
    Ok(parsed)
}

impl Remote {
    /// # Errors
    /// Rejects local transports, ambiguous identifiers, URL credentials
    /// other than SSH usernames, traversal and malformed branches.
    pub fn parse(raw: &str, branch: Option<&str>) -> Result<Self, Invalid> {
        if branch.is_some_and(|s| {
            s.is_empty()
                || s.len() > 1024
                || s.starts_with('-')
                || s.contains("..")
                || s.split('/').any(|p| {
                    p.is_empty()
                        || p.starts_with('.')
                        || p.ends_with('.')
                        || p.as_bytes().ends_with(b".lock")
                })
                || !s
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"/_.-".contains(&b))
        }) {
            return Err(Invalid);
        }
        let url = address(raw)?;
        let mut host = url.host_str().ok_or(Invalid)?.to_ascii_lowercase();
        if let Some(port) = url.port() {
            host.push(':');
            host.push_str(&port.to_string());
        }
        let path = url.path().trim_end_matches('/');
        let path = path.strip_suffix(".git").unwrap_or(path);
        let mut parts = Vec::new();
        for part in path.strip_prefix('/').ok_or(Invalid)?.split('/') {
            let value = percent_decode_str(part)
                .decode_utf8()
                .map_err(|_| Invalid)?;
            if value.is_empty()
                || matches!(value.as_ref(), "." | "..")
                || value.contains(['/', '\\', '@', ':'])
                || value.chars().any(char::is_control)
            {
                return Err(Invalid);
            }
            parts.push(value.into_owned());
        }
        Ok(Self {
            url: url.to_string(),
            host,
            repository: parts.join("/"),
            branch: branch.map(str::to_owned),
        })
    }

    #[must_use]
    pub fn url(&self) -> &str {
        &self.url
    }

    #[must_use]
    pub fn branch(&self) -> Option<&str> {
        self.branch.as_deref()
    }

    /// Use only as a compatibility hint for inspecting a reviewed native
    /// checkout. The private refresh cache uses a fixed-length digest.
    #[must_use]
    pub fn relative_checkout(&self) -> PathBuf {
        let mut repo = self.repository.clone();
        if let Some(branch) = self.branch() {
            repo.push('@');
            repo.push_str(&utf8_percent_encode(branch, NON_ALPHANUMERIC).to_string());
        }
        PathBuf::from("repos")
            .join(self.host.replace(':', "%3A"))
            .join(repo)
    }

    /// Different applications or credential scopes must use separate roots.
    #[must_use]
    pub fn identity(&self) -> String {
        let mut hash = Sha256::new();
        for component in [
            self.host.as_str(),
            self.repository.as_str(),
            self.branch().unwrap_or(""),
        ] {
            hash.update(component.as_bytes());
            hash.update([0]);
        }
        storage::hex(&hash.finalize())
    }

    pub(super) fn source(&self) -> Value {
        let mut value = json!({"type":"git","repository":self.url});
        if let Some(branch) = self.branch() {
            value["branch"] = branch.into();
        }
        value
    }
}
