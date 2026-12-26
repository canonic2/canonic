//! One request's explicit or discovered connection, shared through handoff.
use super::{McpBinding, Prepared, PreparedMcp, hub_tool_decisions};
use crate::policy::Decision;
use crate::review::{Error, integrations};
use std::{path::Path, sync::Arc};

impl Prepared {
    pub(crate) fn explicit_mcp_binding(&self) -> Option<Arc<PreparedMcp>> {
        if self.explicit_access() {
            self.mcp.clone()
        } else {
            None
        }
    }

    /// Bind the call to the server `alias` names for `agent`. `false` leaves
    /// the call to the host's own permissions: no installed integration
    /// matches the server and Hub handed no decision for `tool`.
    pub(crate) fn prepare_mcp(
        &mut self,
        root: &Path,
        cwd: &Path,
        agent: &str,
        alias: &str,
        tool: &str,
    ) -> Result<bool, Error> {
        let connections = self.snapshot.mcp_connections();
        if crate::agents::reserved_mcp_alias(alias) {
            if connections
                .values()
                .any(|c| c.agents.get(agent).is_some_and(|a| a == alias))
            {
                return Err(Error::Invalid(
                    "configured MCP alias conflicts with a host-owned namespace",
                ));
            }
            // Plugin/app connectors have no supported configuration observation.
            // Never answer their host prompt using a repository's alias claim.
            return Ok(false);
        }
        if let Some((server, connection)) = self.snapshot.mcp_connection(agent, alias) {
            let configured = &connection.agents[agent];
            let transport = integrations::mcp_projection(root, agent, server, connection)?;
            integrations::verify_mcp_connection_at(root, cwd, agent, configured, &transport)?;
            let mut active = connections.clone();
            for connection in active.values_mut() {
                connection.enabled &= connection
                    .agents
                    .get(agent)
                    .is_some_and(|alias| !crate::agents::reserved_mcp_alias(alias));
            }
            let resolved = self
                .snapshot
                .resolve_mcp(server, &active, "project")
                .map_err(|_| Error::Invalid("MCP policy matching failed"))?;
            self.mcp = Some(Arc::new(PreparedMcp {
                namespace: alias.into(),
                alias: configured.into(),
                resolved: Arc::new(resolved),
                project_resolved: self
                    .snapshot
                    .project_policy()
                    .and_then(|base| base.resolve_mcp(server, &active, "project").ok()),
                binding: McpBinding::Managed(transport),
                hub: None,
            }));
            return Ok(true);
        }
        if connections.values().any(|c| {
            c.agents.get(agent).is_some_and(|a| {
                crate::agents::mcp_namespace(agent, a).is_ok_and(|encoded| encoded == alias)
            })
        }) {
            return Err(Error::Invalid("MCP project binding is inactive"));
        }
        let Some((host, hub)) = hub_tool_decisions::host_server(
            self.snapshot.has_mcp_integrations(),
            agent,
            root,
            cwd,
            (alias, tool),
            connections,
        )?
        else {
            return Ok(false);
        };
        let server = host.server();
        let resolved = self
            .snapshot
            .resolve_mcp(&server, &host.connections, host.source)
            .map_err(|_| {
                Error::Invalid("MCP integration predicates or connector mappings conflict")
            })?;
        if resolved.matches.is_empty() && hub.is_none() {
            return Ok(false);
        }
        self.mcp = Some(Arc::new(PreparedMcp {
            namespace: alias.into(),
            alias: host.alias,
            resolved: Arc::new(resolved),
            project_resolved: self.snapshot.project_policy().and_then(|base| {
                base.resolve_mcp(&server, &host.connections, host.source)
                    .ok()
            }),
            binding: McpBinding::Observed(host.observation),
            hub,
        }));
        Ok(true)
    }

    /// Whether Hub's definition allows the prepared call's tool, so that an
    /// Allow answers the host's prompt in any agent.
    pub(crate) fn hub_allows_mcp(&self) -> bool {
        self.mcp
            .as_ref()
            .and_then(|mcp| mcp.hub)
            .is_some_and(|hub| hub.decision() == Decision::Allow)
    }
}

impl PreparedMcp {
    pub(crate) fn verify_binding(&self, root: &Path, cwd: &Path, agent: &str) -> Result<(), Error> {
        match &self.binding {
            McpBinding::Managed(transport) => {
                integrations::verify_mcp_connection_at(root, cwd, agent, &self.alias, transport)
            }
            McpBinding::Observed(observation) => observation.verify(),
        }
    }
}
