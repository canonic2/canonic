//! Remote server sources that provisioning workflows create or update: app
//! creation writes the public OAuth client it provisioned into the shared
//! definition, keeping every other setting, then publishes that one server.

use super::{
    Error, Result,
    layout::{self, Layer},
    model::{self, Auth, Connection, HttpUrl},
    publication::{self, Environment, Held, projection::Selection},
    resolve,
    sources::Snapshot,
};
use crate::integrations::mcp_project;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

/// An existing or absent shared definition, read for review.
pub(crate) struct RemoteSource {
    id: String,
    pub(crate) path: PathBuf,
    /// The source folder the definition was read from.
    source: PathBuf,
    bytes: Option<Vec<u8>>,
}

impl RemoteSource {
    pub(crate) fn exists(&self) -> bool {
        self.bytes.is_some()
    }

    /// Read the definition an app is written into. A definition that keeps its
    /// login with Hub stays that way: Hub logs in with the app's client through
    /// its own callback, which the app registers. An API-key definition is
    /// refused, since an app logs in with OAuth.
    pub(crate) fn read_in(root: &layout::Root, id: &str) -> Result<Self> {
        let path = root.definition(Layer::Shared, id);
        let name = path.to_string_lossy().into_owned();
        let bytes = mcp_project::read(&root.path, &path).map_err(Error::Other)?;
        if let Some(bytes) = &bytes {
            match model::server_source(bytes, &name, model::Origin::Shared)?.connection {
                Connection::Http(http) => {
                    if matches!(http.url, HttpUrl::Route(_)) {
                        return Err(Error::invalid(
                            name,
                            "connection.url",
                            "provider apps require a literal remote URL",
                        ));
                    }
                    if matches!(http.auth, Auth::HubSecret { .. }) {
                        return Err(Error::CapabilityUnavailable(format!(
                            "{name}: an app logs in with OAuth, not an API key; set connection.auth.method to oauth"
                        )));
                    }
                }
                Connection::Stdio(_) => {
                    return Err(Error::invalid(
                        name,
                        "connection",
                        "this server is a stdio server, not a remote app",
                    ));
                }
            }
        }
        Ok(Self {
            id: id.to_owned(),
            path,
            source: root.source.clone(),
            bytes,
        })
    }

    /// Refuse when the definition changed after review.
    pub(crate) fn revalidate(&self, root: &Path) -> Result<()> {
        if mcp_project::read(root, &self.path).map_err(Error::Other)? == self.bytes {
            Ok(())
        } else {
            Err(Error::Stale(format!(
                "{} changed after review; review again",
                self.path.display()
            )))
        }
    }

    /// Write the definition with this public OAuth client, keeping its other
    /// settings. The caller holds the project locks.
    pub(crate) fn write(
        &self,
        root: &Path,
        url: &str,
        client_id: &str,
        callback: &model::Callback,
        agents: &[String],
    ) -> Result<()> {
        self.revalidate(root)?;
        let bytes = self.render(url, client_id, callback, agents)?;
        if self.bytes.as_deref() != Some(bytes.as_slice()) {
            mcp_project::publish(root, &self.path, &bytes, true).map_err(Error::Other)?;
        }
        Ok(())
    }

    /// Plan the proposed source without writing it or applying the candidate.
    /// The client ID may be a placeholder until the provider creates the app.
    pub(crate) fn plan(
        &self,
        root: &Path,
        url: &str,
        client_id: &str,
        callback: &model::Callback,
        agents: &[String],
        environment: &Environment,
    ) -> Result<(Snapshot, publication::Plan)> {
        let root = layout::Root {
            path: root.canonicalize()?,
            scope: layout::Scope::Project,
            source: self.source.clone(),
        };
        let mut snapshot = Snapshot::capture(&root)?;
        let previous = snapshot.clone();
        add_agents(&mut snapshot, agents);
        if snapshot
            .definitions
            .get(&self.id)
            .map(|source| source.bytes.as_slice())
            != self.bytes.as_deref()
        {
            return Err(Error::Stale(format!(
                "{} changed after review; review again",
                self.path.display()
            )));
        }
        if !snapshot.definitions.contains_key(&self.id)
            && snapshot.definitions.len() >= super::sources::MAX_DEFINITIONS
        {
            return Err(Error::invalid(
                self.path.to_string_lossy(),
                "",
                "too many shared definitions to add this app",
            ));
        }
        snapshot.definitions.insert(
            self.id.clone(),
            super::sources::Source {
                path: self.path.clone(),
                bytes: self.render(url, client_id, callback, agents)?,
            },
        );
        if snapshot
            .files()
            .map(|source| source.bytes.len())
            .sum::<usize>()
            > super::sources::MAX_TOTAL
        {
            return Err(Error::invalid(
                self.path.to_string_lossy(),
                "",
                "definitions exceed 8 MiB in total",
            ));
        }
        let effective = resolve::resolve(snapshot)?;
        let selection = Selection {
            agents: agents.to_vec(),
            servers: vec![self.id.clone()],
        };
        Ok((
            previous,
            publication::plan_connection_update(&effective, &selection, environment)?,
        ))
    }

    fn render(
        &self,
        url: &str,
        client_id: &str,
        callback: &model::Callback,
        agents: &[String],
    ) -> Result<Vec<u8>> {
        let name = self.path.to_string_lossy().into_owned();
        let mut value = match &self.bytes {
            Some(bytes) => super::yaml::value(bytes, &name)?,
            None => {
                json!({"schema_version": model::SCHEMA_VERSION, "agents": agents, "connection": {"transport": "http", "url": url}})
            }
        };
        let mut auth = value
            .pointer("/connection/auth")
            .filter(|auth| auth["method"] == "oauth")
            .cloned()
            .unwrap_or_else(|| json!({"owner": "native", "method": "oauth"}));
        auth["client_id"] = json!(client_id);
        auth["callback_url"] = json!(callback.callback_url);
        auth["callback_port"] = json!(callback.callback_port);
        value["connection"]["url"] = json!(url);
        value["connection"]["auth"] = auth;
        let text = serde_saphyr::to_string(&value)
            .map_err(|error| Error::Other(anyhow::anyhow!("{error}")))?;
        model::server_source(text.as_bytes(), &name, model::Origin::Shared)?;
        Ok(text.into_bytes())
    }
}

/// Agents chosen for an app join the agents this checkout is set up for.
fn add_agents(snapshot: &mut Snapshot, agents: &[String]) {
    for agent in agents {
        if !snapshot.agents.contains(agent) {
            snapshot.agents.push(agent.clone());
        }
    }
}

/// Publish exactly one server to `agents`, under project locks the caller
/// holds. Agents chosen here join the agents this checkout is set up for.
pub(crate) fn publish(
    root: &layout::Root,
    id: &str,
    agents: &[String],
    held: Held<'_>,
    environment: &Environment,
) -> Result<Value> {
    let mut snapshot = Snapshot::capture(root)?;
    add_agents(&mut snapshot, agents);
    let effective = resolve::resolve(snapshot)?;
    let selection = Selection {
        agents: agents.to_vec(),
        servers: vec![id.to_owned()],
    };
    publication::plan_connection_update(&effective, &selection, environment)?
        .apply_holding(environment, Some(held))
}
