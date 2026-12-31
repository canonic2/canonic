//! A private, account-scoped gateway model catalog. No background work,
//! credential resolution or network access is implicit.
mod endpoint;
mod listings;
#[cfg(feature = "relay")]
pub mod litellm;
pub mod local;
mod metadata;
mod native;
mod proxy;

use super::{Binding, Invalid, Policies};
use crate::{opencode::definitions::merge, storage::LIMIT};
use endpoint::Endpoint;
pub use endpoint::{Authentication, Format, Reply, Request};
pub use native::{Database, Query};
use serde_json::{Map, Value, json};
use std::time::Duration;

pub const REFRESH: Duration = Duration::from_secs(600);

/// A host assertion for this refresh. Increment revision whenever credentials
/// change, even if the same credential reference remains selected.
#[derive(Clone, Copy)]
pub struct Connection<'a> {
    pub binding: Binding<'a>,
    pub account: Option<&'a str>,
    pub revision: u64,
}

impl Connection<'_> {
    fn key(self) -> Result<Value, Invalid> {
        if self.binding.name().is_some_and(|s| !valid(s))
            || self.account.is_some_and(|s| !valid(s))
            || (self.account.is_some() && !matches!(self.binding, Binding::Credential(_)))
        {
            return Err(Invalid);
        }
        let source = match self.binding {
            Binding::Anonymous => Value::Null,
            Binding::Credential(id) => json!({"type":"credential","id":id}),
            Binding::Environment(name) => json!({"type":"env","name":name}),
        };
        Ok(json!({"source":source, "account":self.account, "revision":self.revision}))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    SignedOut,
    Ready,
    Unavailable,
    Invalid,
    Rejected,
    Denied,
}

pub struct Gateway {
    endpoint: Endpoint,
    state: Catalog,
    proxy: Option<proxy::Discovery>,
}

struct Catalog {
    id: String,
    config: Value,
    key: Option<Value>,
    refreshed: Option<Duration>,
    status: Status,
    models: Map<String, Value>,
}

fn valid(id: &str) -> bool {
    !id.is_empty() && id.trim() == id && id.len() <= 4096 && !id.chars().any(char::is_control)
}

fn name(value: &Value) -> Result<&str, Invalid> {
    value.as_str().filter(|s| valid(s)).ok_or(Invalid)
}

impl Gateway {
    /// Use the installed `OpenCode` gateway conventions for Kong, Bifrost
    /// or Portkey. The caller still supplies a reviewed base and credentials.
    /// Rebuild on changes to configuration or the reference database.
    ///
    /// # Errors
    /// Rejects other providers, ambiguous aliases and invalid routes.
    pub fn opencode(id: &str, config: &Value) -> Result<Self, Invalid> {
        let mut gateway = Self::new(id, config)?;
        native::configure(&mut gateway.endpoint, &mut gateway.state.config)?;
        Ok(gateway)
    }

    /// Select the `OpenCode` 2.7 `LiteLLM` plugin's discovery conventions.
    /// Named proxies require a `canonical` value of `litellm`. Supply an
    /// approved base URL and rebuild on each configuration or source change.
    /// Resolve credentials and validate their proxy binding in the host.
    ///
    /// # Errors
    /// Rejects unrelated providers, invalid routes and malformed model overrides.
    pub fn litellm(id: &str, config: &Value) -> Result<Self, Invalid> {
        let mut state = Catalog::new(id, config)?;
        let (endpoint, discovery) = proxy::configure(id, &mut state.config)?;
        Ok(Self {
            endpoint,
            state,
            proxy: Some(discovery),
        })
    }

    /// Build from an admitted provider definition. Rebuild on configuration
    /// changes. Review the endpoint, identity, headers and package before use.
    ///
    /// # Errors
    /// Rejects invalid identities, routes and malformed model overrides.
    pub fn new(id: &str, config: &Value) -> Result<Self, Invalid> {
        Ok(Self {
            endpoint: Endpoint::new(id, config)?,
            state: Catalog::new(id, config)?,
            proxy: None,
        })
    }

    #[must_use]
    pub fn status(&self) -> Status {
        self.state.status
    }

    /// Drop all connection-specific discoveries and the freshness marker.
    pub fn disconnect(&mut self) {
        self.state.disconnect();
    }

    /// Produce a private snapshot for `Selection::resolve_as` under the same
    /// authenticated account. A disconnected or changed connection exposes
    /// configured entries only, with no active routing. Discard old snapshots
    /// on every state or configuration change.
    ///
    /// # Errors
    /// Rejects malformed identities and policy denials.
    pub fn catalog(
        &self,
        connection: Option<Connection<'_>>,
        policies: &Policies,
    ) -> Result<Value, Invalid> {
        self.state.catalog(connection, policies)
    }

    /// Refresh if the connection changed or ten minutes elapsed on the host
    /// clock. Recheck policy even on a cache hit. The optional lookup returns
    /// trusted normalized model metadata by ID. Use `refresh_with` when
    /// different providers publish the same ID.
    /// Transport failures and invalid listings preserve the current same-key
    /// snapshot. A rejected key must be replaced or explicitly disconnected.
    ///
    /// # Errors
    /// Rejects malformed connection assertions before calling the transport.
    pub fn refresh<'a>(
        &mut self,
        now: Duration,
        connection: Connection<'_>,
        policies: &Policies,
        send: impl FnMut(Request<'_>) -> Result<Reply, Invalid>,
        lookup: impl Fn(&str) -> Option<&'a Value>,
    ) -> Result<Status, Invalid> {
        self.refresh_with(now, connection, policies, send, |query| lookup(query.id))
    }

    /// Refresh with provider-aware metadata lookup. Supply only approved,
    /// non-secret definitions. See [Database] for the `OpenCode` search order.
    ///
    /// # Errors
    /// As for [`Self::refresh`].
    pub fn refresh_with<'a>(
        &mut self,
        now: Duration,
        connection: Connection<'_>,
        policies: &Policies,
        mut send: impl FnMut(Request<'_>) -> Result<Reply, Invalid>,
        lookup: impl Fn(Query<'_>) -> Option<&'a Value>,
    ) -> Result<Status, Invalid> {
        let endpoint = &self.endpoint;
        let proxy = self.proxy.as_ref();
        self.state
            .refresh(now, connection, policies, REFRESH, |config| {
                if let Some(source) = proxy {
                    return source.collect(endpoint, config, &mut send, lookup);
                }
                let (format, items) = endpoint.read(config, &mut send)?;
                if endpoint.native {
                    native::normalize(endpoint.authentication, config, items, lookup)
                } else {
                    listings::normalize(endpoint, format, &items, |id| lookup(Query::any(id)))
                }
                .map_err(|_| Status::Invalid)
            })
    }
}

impl Catalog {
    fn new(id: &str, config: &Value) -> Result<Self, Invalid> {
        if !valid(id)
            || id.contains(['/', '#'])
            || !config.is_object()
            || config.get("identity").is_some_and(|x| name(x).is_err())
            || config.get("headers").is_some_and(|x| {
                x.as_object()
                    .is_none_or(|m| m.values().any(|v| !v.is_string()))
            })
            || serde_json::to_vec(config).map_err(|_| Invalid)?.len() as u64 > LIMIT
        {
            return Err(Invalid);
        }
        if let Some(models) = config.get("models") {
            for (alias, model) in models.as_object().ok_or(Invalid)? {
                if !valid(alias)
                    || !model.is_object()
                    || model.get("disabled").is_some_and(|v| !v.is_boolean())
                {
                    return Err(Invalid);
                }
            }
        }
        Ok(Self {
            id: id.into(),
            config: config.clone(),
            key: None,
            refreshed: None,
            status: Status::SignedOut,
            models: Map::new(),
        })
    }

    fn disconnect(&mut self) {
        self.status = Status::SignedOut;
        self.key = None;
        self.refreshed = None;
        self.models.clear();
    }

    fn blocked(&self, policies: &Policies, account: Option<&str>) -> bool {
        let integration = self.config["identity"].as_str().unwrap_or(&self.id);
        policies.provider_blocked(&self.id, integration, account)
    }

    fn refresh(
        &mut self,
        now: Duration,
        connection: Connection<'_>,
        policies: &Policies,
        interval: Duration,
        collect: impl FnOnce(&Value) -> Result<Map<String, Value>, Status>,
    ) -> Result<Status, Invalid> {
        let Ok(key) = connection.key() else {
            self.disconnect();
            return Err(Invalid);
        };
        if self.blocked(policies, connection.account) {
            self.disconnect();
            self.status = Status::Denied;
            return Ok(self.status);
        }
        if self.key.as_ref() != Some(&key) {
            self.disconnect();
            self.key = Some(key);
        } else if self.status == Status::Rejected
            || self
                .refreshed
                .is_some_and(|last| now.checked_sub(last).is_some_and(|age| age < interval))
        {
            return Ok(self.status);
        }
        let result = collect(&self.config);
        self.refreshed = Some(now);
        self.status = match result {
            Ok(models) => {
                self.models = models;
                Status::Ready
            }
            Err(Status::Rejected) => {
                self.models.clear();
                Status::Rejected
            }
            Err(other) => other,
        };
        Ok(self.status)
    }

    fn catalog(
        &self,
        connection: Option<Connection<'_>>,
        policies: &Policies,
    ) -> Result<Value, Invalid> {
        let key = connection.map(Connection::key).transpose()?;
        if self.blocked(policies, connection.and_then(|c| c.account)) {
            return Err(Invalid);
        }
        let current = key.is_some()
            && self.key == key
            && !matches!(self.status, Status::Rejected | Status::Denied);
        let mut data = if current {
            self.models.clone()
        } else {
            Map::new()
        };
        if let Some(configured) = self.config["models"].as_object() {
            for (id, entry) in configured {
                let model = data.entry(id).or_insert_with(|| json!({}));
                merge(model, entry);
            }
        }
        let mut models = Vec::with_capacity(data.len());
        for (id, mut model) in data {
            model["providerID"] = self.id.clone().into();
            model["enabled"] = (model["disabled"] != true).into();
            model["id"] = id.into();
            models.push(model);
        }
        let mut provider = self.config.clone();
        provider.as_object_mut().ok_or(Invalid)?.remove("models");
        provider["id"] = self.id.clone().into();
        provider["activation"] = "enabled".into();
        if let Some(identity) = self.config.get("identity") {
            provider["integrationID"] = identity.clone();
        }
        let active = if current { vec![&self.id] } else { vec![] };
        let source = key
            .as_ref()
            .filter(|_| current)
            .map(|value| &value["source"]);
        Ok(
            json!({"providers":[{"info":provider,"sourceConnection":source}], "models":models, "active":active}),
        )
    }
}
