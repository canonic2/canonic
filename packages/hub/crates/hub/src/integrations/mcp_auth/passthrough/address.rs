//! Passthrough addresses: `/p/<project-id>/<scheme>/<host>[:<port>]/<path>`
//! for a project and `/u/<scheme>/<host>[:<port>]/<path>` at user scope, with
//! the remote URL as the tail. A server Hub logs in to with a preregistered
//! OAuth client names it after the scope: `/p/<project-id>/c/<client-id>/...`.
//! Setup and publication build them; the passthrough and `setup --remove`
//! read them back.

use crate::integrations::agent_config::managed_catalog;
use crate::integrations::mcp_auth::key::{
    Adapter, SessionKey, canonical_resource, valid_project_id,
};
use anyhow::{Context, Result, ensure};

/// A remote server reached through the passthrough.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Address {
    pub(crate) project_id: Option<String>,
    /// The preregistered OAuth client Hub logs in with; `None` for the
    /// server's client registration.
    pub(crate) client_id: Option<String>,
    /// The canonical remote URL.
    pub(crate) remote: String,
    pub(crate) managed: Option<String>,
}

/// Client IDs an address can carry as one path segment without encoding.
fn valid_client_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 256
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"._~-".contains(&byte))
}

impl Address {
    pub(crate) fn new(project_id: Option<&str>, remote: &str) -> Result<Self> {
        if let Some(project) = project_id {
            ensure!(valid_project_id(project), "Invalid project ID: {project}");
        }
        Ok(Self {
            project_id: project_id.map(str::to_owned),
            client_id: None,
            managed: None,
            remote: canonical_resource(remote)?,
        })
    }

    /// This address with the preregistered client Hub logs in with.
    pub(crate) fn with_client(mut self, client_id: &str) -> Result<Self> {
        ensure!(
            valid_client_id(client_id),
            "The OAuth client ID {client_id:?} cannot be part of a passthrough address; it may hold only letters, digits and . _ ~ -"
        );
        self.client_id = Some(client_id.to_owned());
        Ok(self)
    }

    /// Read the path (and query) of a passthrough request.
    pub(crate) fn parse(path_and_query: &str) -> Option<Self> {
        let (path, query) = match path_and_query.split_once('?') {
            Some((path, query)) => (path, Some(query)),
            None => (path_and_query, None),
        };
        let mut rest = path.strip_prefix('/')?;
        let project_id = if let Some(tail) = rest.strip_prefix("p/") {
            let (project, tail) = tail.split_once('/')?;
            if !valid_project_id(project) {
                return None;
            }
            rest = tail;
            Some(project.to_owned())
        } else {
            rest = rest.strip_prefix("u/")?;
            None
        };
        let client_id = match rest.strip_prefix("c/") {
            Some(tail) => {
                let (client, tail) = tail.split_once('/')?;
                if !valid_client_id(client) {
                    return None;
                }
                rest = tail;
                Some(client.to_owned())
            }
            None => None,
        };
        let managed = if let Some(tail) = rest.strip_prefix(managed_catalog::PREFIX) {
            let (encoded, tail) = tail.split_once('/')?;
            managed_catalog::Route::decode(encoded)?;
            rest = tail;
            Some(encoded.to_owned())
        } else {
            None
        };
        let (scheme, tail) = rest.split_once('/')?;
        if !matches!(scheme, "https" | "http") {
            return None;
        }
        let (host, remote_path) = tail.split_once('/').unwrap_or((tail, ""));
        if host.is_empty() {
            return None;
        }
        let mut remote = format!("{scheme}://{host}/{remote_path}");
        if let Some(query) = query {
            remote.push('?');
            remote.push_str(query);
        }
        Some(Self {
            project_id,
            client_id,
            managed,
            remote: canonical_resource(&remote).ok()?,
        })
    }

    /// The path and query of this address.
    pub(crate) fn path(&self) -> String {
        let url = url::Url::parse(&self.remote).expect("a canonical URL parses");
        let mut host = url.host_str().unwrap_or_default().to_owned();
        if let Some(port) = url.port() {
            host = format!("{host}:{port}");
        }
        let mut scope = match &self.project_id {
            Some(project) => format!("/p/{project}"),
            None => "/u".to_owned(),
        };
        if let Some(client) = &self.client_id {
            scope = format!("{scope}/c/{client}");
        }
        if let Some(managed) = &self.managed {
            scope = format!("{scope}/{}{managed}", managed_catalog::PREFIX);
        }
        let mut path = format!("{scope}/{}/{host}{}", url.scheme(), url.path());
        if path.ends_with('/') && url.path() == "/" {
            path.pop();
        }
        if let Some(query) = url.query() {
            path.push('?');
            path.push_str(query);
        }
        path
    }

    /// The full passthrough URL on `port`.
    pub(crate) fn url(&self, port: u16) -> String {
        format!("{}{}", origin(port), self.path())
    }

    /// The OAuth session this address uses: the remote server with Hub's
    /// registered or preregistered client, in its project.
    pub(crate) fn key(&self) -> SessionKey {
        SessionKey {
            resource: self.remote.clone(),
            adapter: Adapter::Oauth,
            client_id: self.client_id.clone(),
            project_id: self.project_id.clone(),
        }
    }

    /// Read a full passthrough URL, as `setup --remove` finds it in an entry.
    pub(crate) fn from_url(url: &str) -> Result<Self> {
        let parsed = url::Url::parse(url).with_context(|| format!("Invalid URL: {url}"))?;
        ensure!(
            parsed.scheme() == "http" && parsed.host_str() == Some("127.0.0.1"),
            "Not a Hub passthrough address: {url}"
        );
        let mut path = parsed.path().to_owned();
        if let Some(query) = parsed.query() {
            path.push('?');
            path.push_str(query);
        }
        Self::parse(&path).with_context(|| format!("Not a Hub passthrough address: {url}"))
    }
}

/// The passthrough's origin, which is also its OAuth issuer.
pub(crate) fn origin(port: u16) -> String {
    format!("http://127.0.0.1:{port}")
}

#[cfg(test)]
mod tests {
    use super::*;

    const PROJECT: &str = "3f9c2a7e-5b1d-4e8a-9c64-0d2f71b8a913";

    #[test]
    fn project_and_user_addresses_round_trip() {
        let project = Address::new(Some(PROJECT), "https://mcp.example.com/mcp").unwrap();
        assert_eq!(
            project.url(4850),
            format!("http://127.0.0.1:4850/p/{PROJECT}/https/mcp.example.com/mcp")
        );
        assert_eq!(Address::parse(&project.path()), Some(project.clone()));
        assert_eq!(Address::from_url(&project.url(4850)).unwrap(), project);

        let user = Address::new(None, "https://mcp.example.com/v1?tenant=acme").unwrap();
        assert_eq!(user.path(), "/u/https/mcp.example.com/v1?tenant=acme");
        assert_eq!(Address::parse(&user.path()), Some(user));

        let root = Address::new(None, "https://mcp.example.com").unwrap();
        assert_eq!(root.path(), "/u/https/mcp.example.com");
        assert_eq!(Address::parse(&root.path()), Some(root));

        let loopback = Address::new(None, "http://127.0.0.1:8080/mcp").unwrap();
        assert_eq!(loopback.path(), "/u/http/127.0.0.1:8080/mcp");
        assert_eq!(Address::parse(&loopback.path()), Some(loopback));
    }

    #[test]
    fn invalid_addresses_are_refused() {
        for path in [
            "/mcp",
            "/p/acme/https/mcp.example.com/mcp",
            "/u/ftp/mcp.example.com/mcp",
            "/u/http/mcp.example.com/mcp",
            "/u/https/",
            "/x/https/mcp.example.com",
        ] {
            assert_eq!(Address::parse(path), None, "{path}");
        }
        assert!(Address::from_url("https://mcp.example.com/u/https/mcp.example.com").is_err());
    }

    #[test]
    fn a_preregistered_client_is_part_of_the_address_and_the_session() {
        let address = Address::new(Some(PROJECT), "https://mcp.example.com/mcp")
            .unwrap()
            .with_client("1234.5678")
            .unwrap();
        assert_eq!(
            address.path(),
            format!("/p/{PROJECT}/c/1234.5678/https/mcp.example.com/mcp")
        );
        assert_eq!(Address::parse(&address.path()), Some(address.clone()));
        assert_eq!(address.key().client_id.as_deref(), Some("1234.5678"));
        let user = Address::new(None, "https://mcp.example.com/mcp")
            .unwrap()
            .with_client("acme-app")
            .unwrap();
        assert_eq!(user.path(), "/u/c/acme-app/https/mcp.example.com/mcp");
        assert_eq!(Address::parse(&user.path()), Some(user));
        let unsafe_client = Address::new(None, "https://mcp.example.com/mcp")
            .unwrap()
            .with_client("acme/app");
        assert!(unsafe_client.is_err());
        assert_eq!(Address::parse("/u/c//https/mcp.example.com/mcp"), None);
    }

    #[test]
    fn the_session_key_is_the_remote_server_and_project() {
        let address = Address::new(Some(PROJECT), "https://mcp.example.com/mcp").unwrap();
        let key = address.key();
        assert_eq!(key.resource, "https://mcp.example.com/mcp");
        assert_eq!(key.project_id.as_deref(), Some(PROJECT));
        assert_eq!(key.client_id, None);
    }
}
