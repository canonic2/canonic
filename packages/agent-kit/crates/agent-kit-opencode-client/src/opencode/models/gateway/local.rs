//! Native local model discovery. Only a host callback can contact a server.
mod cards;
mod ollama;

use super::{Catalog, Connection, Endpoint, Invalid, Policies, Reply, Status};
use crate::{
    document,
    opencode::{
        config::Settings,
        plugins::{Candidate, Kind},
    },
    storage::LIMIT,
};
use serde_json::{Value, json};
use std::time::Duration;
use url::Url;

/// Native polling interval and per-request timeout. These are suggestions
/// for an application-owned clock and transport.
pub const REFRESH: Duration = Duration::from_secs(30);
pub const TIMEOUT: Duration = Duration::from_secs(15);

/// How to handle missing or conflicting local server metadata.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Discovery {
    /// Require every inspection. Prefer architecture-specific limits and
    /// cap active instances by the advertised model maximum.
    #[default]
    Complete,
    /// Skip unavailable Ollama inspections, use the first context field
    /// and prefer active LM Studio limits over the unloaded maximum.
    OpenCode,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Provider {
    Ollama,
    LmStudio,
    Vllm,
}

impl Provider {
    #[must_use]
    pub fn id(self) -> &'static str {
        match self {
            Self::Ollama => "ollama",
            Self::LmStudio => "lmstudio",
            Self::Vllm => "vllm",
        }
    }

    fn default_url(self) -> &'static str {
        match self {
            Self::Ollama => "http://127.0.0.1:11434/v1",
            Self::LmStudio => "http://127.0.0.1:1234/v1",
            Self::Vllm => "http://127.0.0.1:8000/v1",
        }
    }

    /// Apply built-in plugin controls and prepare an isolated inventory.
    /// Returns `None` when discovery is disabled. Rebuild on settings changes.
    /// Review the base URL, configured headers and credential scope before use.
    ///
    /// # Errors
    /// Rejects invalid controls, provider definitions and discovery routes.
    pub fn plan(self, settings: &Settings) -> Result<Option<Inventory>, Invalid> {
        self.plan_with_base(settings, Some(self.default_url()))
    }

    /// Supply an application-owned fallback base URL. Pass `None` on a
    /// remote host to discover only explicitly configured local servers.
    /// A disabled plugin or absent address produces no inventory.
    ///
    /// # Errors
    /// Rejects invalid controls, provider definitions and discovery routes.
    pub fn plan_with_base(
        self,
        settings: &Settings,
        fallback: Option<&str>,
    ) -> Result<Option<Inventory>, Invalid> {
        let id = self.id();
        let plugin = format!("opencode.provider.{id}");
        if !settings.plugins()?.selected(
            &Candidate {
                id: &plugin,
                configured: &plugin,
                resolved: &plugin,
                kind: Kind::Builtin,
            },
            true,
        )? {
            return Ok(None);
        }
        let values = settings.values();
        let mut config = match values.get("providers") {
            Some(providers) => providers.as_object().ok_or(Invalid)?.get(id).cloned(),
            None => None,
        }
        .unwrap_or_else(|| json!({}));
        if !config.is_object() || config.get("settings").is_some_and(|s| !s.is_object()) {
            return Err(Invalid);
        }
        if config["settings"].get("baseURL").is_none() {
            let Some(base) = fallback else {
                return Ok(None);
            };
            config["settings"]["baseURL"] = base.into();
        }
        let mut base = Endpoint::base(&config)?;
        let path = base.path().trim_end_matches('/');
        let prefix = match self {
            Self::Ollama => path.strip_suffix("/api"),
            Self::LmStudio => path.strip_suffix("/api/v1"),
            Self::Vllm => None,
        }
        .or_else(|| path.strip_suffix("/v1"))
        .unwrap_or(path);
        if prefix.starts_with("//") {
            return Err(Invalid);
        }
        base.set_path(&format!("{prefix}/"));
        Ok(Some(Inventory {
            provider: self,
            base,
            state: Catalog::new(id, &config)?,
            discovery: Discovery::Complete,
            inspections: ollama::Cache::default(),
        }))
    }
}

/// One private request. Send a GET when `body` is absent or a JSON POST
/// otherwise. The host selects authentication and limits response sizes,
/// deadlines and redirects. Never attach credentials to an unreviewed URL.
pub struct Request<'a> {
    pub url: &'a Url,
    pub headers: Option<&'a Value>,
    pub identity: Option<&'a str>,
    pub body: Option<&'a Value>,
}

pub struct Inventory {
    provider: Provider,
    base: Url,
    state: Catalog,
    discovery: Discovery,
    inspections: ollama::Cache,
}

impl Inventory {
    /// Change the discovery policy, discarding results collected under a
    /// different policy.
    #[must_use]
    pub fn with_discovery(mut self, discovery: Discovery) -> Self {
        if self.discovery != discovery {
            self.disconnect();
            self.discovery = discovery;
        }
        self
    }

    #[must_use]
    pub fn status(&self) -> Status {
        self.state.status
    }

    /// Drop the last complete list, rejection state and refresh time.
    pub fn disconnect(&mut self) {
        self.state.disconnect();
        self.inspections.clear();
    }

    /// Build a private snapshot for model selection, with explicit overrides
    /// applied last. Discard previous snapshots on configuration or key changes.
    ///
    /// # Errors
    /// Rejects invalid identities and policy denials.
    pub fn catalog(
        &self,
        connection: Option<Connection<'_>>,
        policies: &Policies,
    ) -> Result<Value, Invalid> {
        let mut catalog = self.state.catalog(connection, policies)?;
        if self.discovery == Discovery::OpenCode
            && !self.state.models.is_empty()
            && catalog["active"].get(0).is_some()
        {
            let info = catalog["providers"][0]["info"]
                .as_object_mut()
                .ok_or(Invalid)?;
            let label = match self.provider {
                Provider::Ollama => "Ollama",
                Provider::LmStudio => "LM Studio",
                Provider::Vllm => "vLLM",
            };
            info.entry("name").or_insert_with(|| label.into());
            info.entry("package")
                .or_insert_with(|| "@opencode/ai/providers/openai-compatible".into());
            info.get_mut("settings")
                .ok_or(Invalid)?
                .as_object_mut()
                .ok_or(Invalid)?
                .entry("provider")
                .or_insert_with(|| self.provider.id().into());
            for model in catalog["models"].as_array_mut().ok_or(Invalid)? {
                let id = model["id"].as_str().ok_or(Invalid)?;
                if self.state.models.contains_key(id) && model.get("modelID").is_none() {
                    model["modelID"] = model["id"].clone();
                }
            }
        }
        Ok(catalog)
    }

    /// Refresh on the caller's clock and interval. Check provider policy on
    /// cache hits too. A failed discovery preserves only the same connection's
    /// last complete list. A rejected credential clears it until rotation.
    ///
    /// # Errors
    /// Rejects invalid connection assertions before calling the transport.
    pub fn refresh(
        &mut self,
        now: Duration,
        interval: Duration,
        connection: Connection<'_>,
        policies: &Policies,
        mut send: impl FnMut(Request<'_>) -> Result<Reply, Invalid>,
    ) -> Result<Status, Invalid> {
        let base = &self.base;
        let provider = self.provider;
        if connection.key().as_ref().ok() != self.state.key.as_ref() {
            self.inspections.clear();
        }
        let result = self
            .state
            .refresh(now, connection, policies, interval, |config| {
                let mut remaining = LIMIT;
                let mut read = |path: &str, body: Option<&Value>| {
                    let url = base.join(path).map_err(|_| Status::Invalid)?;
                    let reply = send(Request {
                        url: &url,
                        headers: config.get("headers"),
                        identity: config["identity"].as_str(),
                        body,
                    })
                    .map_err(|_| Status::Unavailable)?;
                    if matches!(reply.status, 401 | 403) {
                        return Err(Status::Rejected);
                    }
                    remaining = remaining
                        .checked_sub(reply.body.len() as u64)
                        .ok_or(Status::Invalid)?;
                    if !(200..=299).contains(&reply.status) {
                        return Err(Status::Unavailable);
                    }
                    if path == "health" {
                        return Ok(Value::Null);
                    }
                    document::parse_json_object(&reply.body).map_err(|_| Status::Invalid)
                };
                match provider {
                    Provider::Ollama => {
                        let list = read("api/tags", None)?;
                        ollama::models(&list, &mut self.inspections, self.discovery, |name| {
                            read("api/show", Some(&json!({"model":name})))
                        })
                    }
                    Provider::LmStudio => {
                        cards::studio(&read("api/v1/models", None)?, self.discovery)
                    }
                    Provider::Vllm => {
                        read("health", None)?;
                        cards::vllm(&read("v1/models", None)?)
                    }
                }
            });
        if self.state.key.is_none() || self.state.status == Status::Rejected {
            self.inspections.clear();
        }
        result
    }
}
