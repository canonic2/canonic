//! Checkout-portable tool definitions, separate from private approval evidence.

use super::{Binding, bound_checkout};
use crate::integrations::{
    agent_config::{catalog, layout, model, sources},
    mcp_project,
};
use anyhow::{Context as _, Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

pub(crate) const PREFIX: &str = "catalog/v1/";

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Address {
    pub(crate) server: String,
    pub(crate) route: model::RouteReference,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) exposure: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) startup: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) approval: Option<Approval>,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Approval {
    pub(crate) entry: String,
    pub(crate) generation: String,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Snapshot {
    version: u32,
    server: String,
    route: model::RouteReference,
    pub(crate) tools: BTreeMap<String, Value>,
}

pub(crate) fn path(server: &str) -> PathBuf {
    Path::new(layout::SOURCE)
        .join("mcp")
        .join(format!("{server}.catalog.json"))
}

impl Snapshot {
    pub(crate) fn from_tools(
        server: &str,
        route: &model::RouteReference,
        tools: BTreeMap<String, Value>,
    ) -> Self {
        Self {
            version: 1,
            server: server.into(),
            route: discovery_route(route),
            tools,
        }
    }

    pub(crate) fn save(&self, root: &Path) -> Result<PathBuf> {
        ensure!(
            layout::valid_id(&self.server),
            "Invalid workspace MCP server ID"
        );
        let file = path(&self.server);
        let mut bytes = serde_json::to_vec(self)?;
        bytes.push(b'\n');
        if mcp_project::read_bounded(root, &file, catalog::MAX_BYTES)?.as_deref() != Some(&bytes) {
            mcp_project::publish_bounded(root, &file, &bytes, true, catalog::MAX_BYTES)?;
        }
        Ok(file)
    }

    pub(crate) fn read(root: &Path, server: &str, route: &model::RouteReference) -> Result<Self> {
        ensure!(layout::valid_id(server), "Invalid workspace MCP server ID");
        let file = path(server);
        let recovery = || {
            format!(
                "Refresh {} with `hub mcp catalog probe {server}`",
                file.display()
            )
        };
        let bytes =
            mcp_project::read_bounded(root, &file, catalog::MAX_BYTES)?.with_context(recovery)?;
        let snapshot: Self = serde_json::from_slice(&bytes).ok().with_context(recovery)?;
        ensure!(
            snapshot.version == 1
                && snapshot.server == server
                && discovery_route(&snapshot.route) == discovery_route(route)
                && snapshot.tools.len() <= catalog::MAX_TOOLS
                && snapshot
                    .tools
                    .iter()
                    .all(|(name, tool)| catalog::tool_name(tool) == Some(name.as_str())),
            "{}",
            recovery()
        );
        Ok(snapshot)
    }
}

fn discovery_route(route: &model::RouteReference) -> model::RouteReference {
    let mut route = route.clone();
    route.start = model::RouteStart::Explicit;
    route
}

impl Address {
    pub(crate) fn load(
        &self,
        binding: &Binding,
    ) -> Result<(Snapshot, Option<Vec<String>>, PathBuf)> {
        let checkout = bound_checkout(binding)?;
        ensure!(
            layout::valid_id(&self.server) && self.route.catalog,
            "Invalid shared MCP catalog binding"
        );
        let relative = Path::new(".hub/mcp").join(format!("{}.yml", self.server));
        let source = sources::read(&binding.checkout, &relative)?.with_context(|| {
            format!(
                "Missing {}. Run `hub setup` after restoring the definition",
                relative.display()
            )
        })?;
        let definition =
            model::server_source(&source.bytes, &source.name(), model::Origin::Shared)?;
        ensure!(
            definition.enabled != Some(false) && definition.connection.route() == Some(&self.route),
            "Workspace MCP definition changed. Run `hub setup` to update the agent entry"
        );
        let exposure = match (definition.exposure.and_then(|e| e.tools), &self.exposure) {
            (Some(mut shared), Some(published)) => {
                shared.retain(|name| published.contains(name));
                Some(shared)
            }
            (Some(shared), None) => Some(shared),
            (None, published) => published.clone(),
        };
        Ok((
            Snapshot::read(&binding.checkout, &self.server, &self.route)?,
            exposure,
            checkout.project,
        ))
    }
}
