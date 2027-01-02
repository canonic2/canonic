//! Keep stable credential identity separate from per-run connection aliases.

use crate::request::Grant;
use base64::Engine as _;
use canonic_connection_kit_oauth::is_loopback;
use canonic_connection_kit_store::{CredentialStore, Secret, StoreError};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use url::Url;

/// Authentication used by a trusted account definition. A raw API key
/// goes only to the X-API-Key header. A bearer can also come from OAuth.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Authentication {
    Anonymous,
    Bearer,
    ApiKey,
}

/// A specific account at one resource. The provider and account identifiers
/// are chosen by the host, never inferred from a provider's display label.
#[derive(Clone)]
pub struct Account {
    id: String,
    pub(crate) endpoint: Url,
    pub(crate) authentication: Authentication,
}

impl Account {
    /// The endpoint is fixed before a caller can use this account. For
    /// separate authorization domains include the issuer, client or project
    /// in the host's stable provider identifier.
    ///
    /// # Errors
    /// Rejects missing identities, URL credentials, fragments, queries and
    /// cleartext endpoints outside loopback.
    pub fn new(
        provider: &str,
        account: &str,
        endpoint: &str,
        authentication: Authentication,
    ) -> Result<Self, Error> {
        let endpoint = Url::parse(endpoint).map_err(|_| Error::Endpoint)?;
        if endpoint.host().is_none()
            || !endpoint.username().is_empty()
            || endpoint.password().is_some()
            || endpoint.fragment().is_some()
            || endpoint.query().is_some()
            || !(endpoint.scheme() == "https"
                || (endpoint.scheme() == "http" && endpoint.host_str().is_some_and(is_loopback)))
        {
            return Err(Error::Endpoint);
        }
        if provider.trim().is_empty() || account.trim().is_empty() {
            return Err(Error::Identity);
        }
        let kind = match authentication {
            Authentication::Anonymous => "anonymous",
            Authentication::Bearer => "bearer",
            Authentication::ApiKey => "api_key",
        };
        let mut hash = Sha256::new();
        for part in ["connection-v1", provider, account, endpoint.as_str(), kind] {
            hash.update((part.len() as u64).to_be_bytes());
            hash.update(part.as_bytes());
        }
        Ok(Self {
            id: base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(hash.finalize()),
            endpoint,
            authentication,
        })
    }

    /// An opaque native store key independent of any alias.
    #[must_use]
    pub fn id(&self) -> &str {
        &self.id
    }

    /// Store an authorized token set, replacing the old set. The host
    /// serializes writers, refreshes tokens and records expiry.
    ///
    /// # Errors
    /// Refuses invalid headers, anonymous accounts and storage failures.
    pub fn connect(&self, store: &dyn CredentialStore, secret: &Secret) -> Result<(), Error> {
        if self.authentication == Authentication::Anonymous {
            return Err(Error::Denied);
        }
        check_token(&secret.access_token)?;
        store.write(self.id(), secret)?;
        Ok(())
    }

    /// Remove local credentials. Use [`canonic_connection_kit_oauth::revoke`] separately for
    /// providers that support remote revocation.
    ///
    /// # Errors
    /// Propagates storage failures, including a locked keychain.
    pub fn disconnect(&self, store: &dyn CredentialStore) -> Result<(), Error> {
        Ok(store.delete(self.id())?)
    }
}

fn check_token(value: &str) -> Result<(), Error> {
    if value.is_empty() || !value.bytes().all(|b| b.is_ascii_graphic()) {
        return Err(Error::Credential);
    }
    Ok(())
}

/// HTTP verbs accepted by the bounded JSON client.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd, Deserialize)]
#[serde(rename_all = "UPPERCASE")]
pub enum Method {
    Get,
    Post,
    Put,
    Patch,
    Delete,
}

/// Explicit allow lists. No wildcard, prefix match or implicit default.
/// A raw HTTP grant is deliberately distinct from calling an MCP tool.
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum Access {
    Http(BTreeSet<Method>),
    Mcp(BTreeSet<String>),
    /// Host-approved operations only. No generic HTTP access through this alias.
    Api(BTreeMap<String, crate::Api>),
}

/// The operation requested by the workflow host.
#[derive(Clone, Copy, Debug)]
pub enum Operation<'a> {
    Http(Method),
    Mcp(&'a str),
}

impl Access {
    fn permits(&self, operation: Operation<'_>) -> bool {
        match (self, operation) {
            (Self::Http(allowed), Operation::Http(method)) => allowed.contains(&method),
            (Self::Mcp(allowed), Operation::Mcp(name)) => allowed.contains(name),
            _ => false,
        }
    }
}

/// A host builds a fresh set of authorized aliases for each run. This object
/// never enumerates, guesses or falls back to another stored account.
#[derive(Clone)]
pub struct Connections {
    store: Arc<dyn CredentialStore>,
    pub(crate) bindings: BTreeMap<String, (Account, Access)>,
}

impl Connections {
    pub fn new(store: Arc<dyn CredentialStore>) -> Self {
        Self {
            store,
            bindings: BTreeMap::new(),
        }
    }

    /// # Errors
    /// Duplicate or invalid names leave the original binding untouched.
    pub fn bind(&mut self, alias: &str, account: Account, access: Access) -> Result<(), Error> {
        if alias.is_empty()
            || !alias
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
        {
            return Err(Error::Identity);
        }
        if self.bindings.contains_key(alias) {
            return Err(Error::Duplicate);
        }
        if let Access::Api(operations) = &access {
            for (key, operation) in operations {
                if key.trim().is_empty() {
                    return Err(Error::Identity);
                }
                operation.validate()?;
            }
        }
        self.bindings.insert(alias.to_owned(), (account, access));
        Ok(())
    }

    /// Check permission without touching the operating system's store.
    #[must_use]
    pub fn allows(&self, alias: &str, op: Operation<'_>) -> bool {
        self.bindings
            .get(alias)
            .is_some_and(|(_, access)| access.permits(op))
    }

    /// Obtain one operation's credential at dispatch time. The grant belongs
    /// only to the trusted transport. Never return it to a script or a caller.
    ///
    /// # Errors
    /// Denies absent or unauthorized aliases before reading credentials.
    /// A missing, malformed or unavailable token never falls back to anonymous.
    pub fn authorize<'a>(&'a self, alias: &str, op: Operation<'a>) -> Result<Grant<'a>, Error> {
        let (account, _) = self
            .bindings
            .get(alias)
            .filter(|(_, access)| access.permits(op))
            .ok_or(Error::Denied)?;
        self.grant(account, op)
    }

    pub(crate) fn grant<'a>(
        &self,
        account: &'a Account,
        op: Operation<'a>,
    ) -> Result<Grant<'a>, Error> {
        let secret = if account.authentication == Authentication::Anonymous {
            None
        } else {
            let secret = self.store.read(account.id())?.ok_or(Error::Disconnected)?;
            check_token(&secret.access_token)?;
            Some(secret)
        };
        Ok(Grant::new(account, op, secret.as_ref()))
    }
}

/// Stable failure classes without request bodies or credentials.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("invalid connection identity")]
    Identity,
    #[error("connection aliases must be unique")]
    Duplicate,
    #[error("invalid connection endpoint")]
    Endpoint,
    #[error("connection does not grant this operation")]
    Denied,
    #[error("the account is disconnected")]
    Disconnected,
    #[error("invalid credential")]
    Credential,
    #[error(transparent)]
    Store(#[from] StoreError),
    #[error("this method cannot carry a body")]
    Body,
    #[error("the response is too large or unreadable")]
    Response,
    #[error("connection failed before dispatch")]
    Unavailable,
    #[error("request outcome unknown")]
    Transport,
}
