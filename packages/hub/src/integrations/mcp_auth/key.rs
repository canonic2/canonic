//! Session identity: canonical resource URLs, project IDs, adapters and the
//! remote servers passthrough entries reach.

pub(crate) use crate::integrations::mcp_config::bridge::new_project_id;
use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fmt::Write;

/// How a session authenticates to its server. Standard MCP OAuth is the only
/// adapter; a provider adapter is added only for a provider that cannot use it.
#[derive(
    Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq, Eq, Hash, PartialOrd, Ord,
)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Adapter {
    #[default]
    Oauth,
}

/// The server, adapter, OAuth client and project a session belongs to.
/// A missing client ID means a dynamically registered client; a missing
/// project ID means user scope.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[serde(deny_unknown_fields)]
pub(crate) struct SessionKey {
    pub(crate) resource: String,
    #[serde(default)]
    pub(crate) adapter: Adapter,
    pub(crate) client_id: Option<String>,
    pub(crate) project_id: Option<String>,
}

impl SessionKey {
    /// A stable, secret-free identifier used for record names and store entries.
    pub(crate) fn id(&self) -> String {
        let mut hash = Sha256::new();
        let adapter = match self.adapter {
            Adapter::Oauth => "oauth",
        };
        for part in [
            "hub-mcp-auth-v1",
            &self.resource,
            adapter,
            self.client_id.as_deref().unwrap_or(""),
            self.project_id.as_deref().unwrap_or(""),
        ] {
            hash.update(part.as_bytes());
            hash.update([0]);
        }
        let mut id = String::with_capacity(32);
        for byte in &hash.finalize()[..16] {
            let _ = write!(id, "{byte:02x}");
        }
        id
    }
}

/// The remote server a passthrough entry reaches, with the agent's own OAuth
/// client settings when the entry names them. Public values only.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Target {
    pub(crate) url: String,
    pub(crate) client_id: Option<String>,
    pub(crate) callback_url: Option<String>,
    pub(crate) callback_port: Option<u16>,
    pub(crate) project_id: Option<String>,
}

impl Target {
    pub(crate) fn validate(&self) -> Result<()> {
        canonical_resource(&self.url)?;
        if let Some(project) = &self.project_id {
            ensure!(valid_project_id(project), "Invalid project ID: {project}");
        }
        if let Some(client) = &self.client_id {
            ensure!(
                !client.is_empty() && client.len() <= 512 && !client.chars().any(char::is_control),
                "Invalid OAuth client ID"
            );
        }
        if let Some(callback) = &self.callback_url {
            let parsed = url::Url::parse(callback).context("Invalid callback URL")?;
            ensure!(
                parsed.scheme() == "http" && parsed.host_str().is_some_and(is_loopback),
                "The callback URL must be a loopback http address"
            );
        }
        Ok(())
    }

    pub(crate) fn key(&self) -> Result<SessionKey> {
        Ok(SessionKey {
            resource: canonical_resource(&self.url)?,
            adapter: Adapter::Oauth,
            client_id: self.client_id.clone(),
            project_id: self.project_id.clone(),
        })
    }
}

/// The canonical resource URL (RFC 8707): lowercase scheme and host, no
/// fragment, no default port and no trailing slash on an empty path. Remote
/// servers use https; plain http is accepted only for loopback hosts.
pub(crate) fn canonical_resource(raw: &str) -> Result<String> {
    let mut url = url::Url::parse(raw).with_context(|| format!("Invalid server URL: {raw}"))?;
    let host = url
        .host_str()
        .context("The server URL needs a host")?
        .to_owned();
    match url.scheme() {
        "https" => {}
        "http" if is_loopback(&host) => {}
        _ => bail!("The server URL must use https: {raw}"),
    }
    ensure!(
        url.username().is_empty() && url.password().is_none(),
        "The server URL must not contain credentials"
    );
    url.set_fragment(None);
    let mut text = url.to_string();
    if url.path() == "/" && url.query().is_none() {
        text.pop();
    }
    Ok(text)
}

pub(crate) fn is_loopback(host: &str) -> bool {
    matches!(host, "localhost" | "127.0.0.1" | "[::1]" | "::1")
}

pub(crate) fn valid_project_id(id: &str) -> bool {
    id.len() == 36
        && id.char_indices().all(|(index, c)| {
            if matches!(index, 8 | 13 | 18 | 23) {
                c == '-'
            } else {
                c.is_ascii_hexdigit() && !c.is_ascii_uppercase()
            }
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resources_are_canonical_and_remote_http_is_refused() {
        assert_eq!(
            canonical_resource("HTTPS://MCP.Example.com:443/mcp#top").unwrap(),
            "https://mcp.example.com/mcp"
        );
        assert_eq!(
            canonical_resource("https://mcp.example.com/").unwrap(),
            "https://mcp.example.com"
        );
        assert_eq!(
            canonical_resource("http://127.0.0.1:8080/mcp").unwrap(),
            "http://127.0.0.1:8080/mcp"
        );
        assert!(canonical_resource("http://mcp.example.com/mcp").is_err());
        assert!(canonical_resource("https://user:secret@mcp.example.com/mcp").is_err());
    }

    #[test]
    fn keys_separate_projects_and_clients() {
        let key = |client: Option<&str>, project: Option<&str>| SessionKey {
            resource: "https://mcp.example.com/mcp".into(),
            adapter: Adapter::Oauth,
            client_id: client.map(Into::into),
            project_id: project.map(Into::into),
        };
        let a = key(
            Some("1234.5678"),
            Some("3f9c2a7e-5b1d-4e8a-9c64-0d2f71b8a913"),
        );
        let b = key(
            Some("1234.5678"),
            Some("0f9c2a7e-5b1d-4e8a-9c64-0d2f71b8a913"),
        );
        let user = key(Some("1234.5678"), None);
        let dynamic = key(None, None);
        let ids = [a.id(), b.id(), user.id(), dynamic.id()];
        assert!(ids.iter().all(|id| id.len() == 32));
        for (index, id) in ids.iter().enumerate() {
            assert!(!ids[index + 1..].contains(id));
        }
        assert_eq!(a.id(), a.clone().id());
    }

    #[test]
    fn generated_project_ids_are_valid_v4_uuids() {
        let id = new_project_id().unwrap();
        assert!(valid_project_id(&id), "{id}");
        assert_eq!(&id[14..15], "4");
        assert_ne!(id, new_project_id().unwrap());
        assert!(!valid_project_id("3F9C2A7E-5B1D-4E8A-9C64-0D2F71B8A913"));
        assert!(!valid_project_id("acme"));
    }

    #[test]
    fn targets_refuse_remote_callbacks() {
        let target = Target {
            url: "https://mcp.example.com/mcp".into(),
            client_id: Some("1234.5678".into()),
            callback_url: Some("http://localhost:3118/callback".into()),
            callback_port: None,
            project_id: None,
        };
        target.validate().unwrap();
        let remote = Target {
            callback_url: Some("https://example.com/callback".into()),
            ..target
        };
        assert!(remote.validate().is_err());
    }
}
