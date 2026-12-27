//! Request-time connection matching over retained integration predicates.
use super::Plan;
use crate::{
    mcp_connections::{Connection, Connections},
    policy::{Decision, Error, rules::Rule, selectors},
};
use serde::Serialize;
use serde_json::{Value, json};
use std::collections::BTreeMap;

#[derive(Clone)]
pub struct ResolvedMcp {
    pub(crate) revision: String,
    pub project_id: Option<String>,
    pub server: String,
    pub(crate) connection: Option<Connection>,
    pub source: String,
    /// Private exact-approval binding; never public match provenance.
    pub connection_digest: Option<String>,
    pub matches: Vec<McpMatch>,
    pub(super) bindings: Vec<BTreeMap<String, Vec<String>>>,
}

#[derive(Clone, Serialize)]
pub struct McpMatch {
    pack: String,
    version: String,
    integration: String,
}

impl ResolvedMcp {
    pub(crate) fn matches_gate(&self) -> bool {
        self.matches.iter().any(|matched| {
            matched.integration == "gate"
                && (matched.pack == "canonic/gate"
                    || matched
                        .pack
                        .split_once('/')
                        .is_some_and(|(_, id)| id == "canonic/gate"))
        })
    }

    #[must_use]
    pub fn facts(&self, arguments: &Value) -> Option<Value> {
        let mut facts = self.connection.as_ref()?.facts(arguments);
        if self.source == "project" {
            facts["id"] = json!(self.server);
        } else if self.source.starts_with("host-") {
            facts["source"] = json!(self.source);
            for evidence in facts["evidence_sources"].as_object_mut()?.values_mut() {
                if evidence["source"] == "reviewed-connection" {
                    evidence["source"] = json!("observed-connection");
                }
            }
        }
        Some(facts)
    }
}

impl Plan {
    pub(crate) fn has_mcp_tool_permissions(&self) -> bool {
        self.metadata.packs.iter().any(|pack| {
            pack.document
                .mcp_integrations
                .values()
                .any(crate::mcp_connections::Integration::declares_tool_permissions)
        })
    }

    /// The strictest whole-tool decision that matching integrations declare
    /// for `agent`'s alias of this connection.
    pub(crate) fn mcp_tool_permissions(
        &self,
        connection: &Connection,
        agent: &str,
    ) -> Result<BTreeMap<String, Decision>, Error> {
        let mut decisions = BTreeMap::<String, Decision>::new();
        if !connection.enabled || !connection.agents.contains_key(agent) {
            return Ok(decisions);
        }
        for pack in &self.metadata.packs {
            let association = connection.packs.get(&pack.document.id);
            for (name, integration) in &pack.document.mcp_integrations {
                let Some(permissions) = integration.tool_permissions(agent) else {
                    continue;
                };
                if association.is_some_and(|selected| selected != name)
                    || !integration.matches(connection)?
                {
                    continue;
                }
                for (tool, &decision) in permissions {
                    decisions
                        .entry(tool.clone())
                        .and_modify(|current| *current = (*current).max(decision))
                        .or_insert(decision);
                }
            }
        }
        Ok(decisions)
    }

    pub(crate) fn has_mcp_integrations(&self) -> bool {
        self.metadata
            .packs
            .iter()
            .any(|p| !p.document.mcp_integrations.is_empty())
    }

    /// The strictest decision a current custom rule can give for `tool` on
    /// `server`, or on any server when `server` is `None`. `None` means no
    /// rule names the tool. A rule's other conditions can still leave a call
    /// undecided.
    pub(crate) fn custom_mcp_rule(
        &self,
        server: Option<&str>,
        tool: &str,
    ) -> Result<Option<Decision>, Error> {
        let mut strictest = None;
        for domain in ["mcp", "exact_request"] {
            let query = super::query(8, domain);
            for position in self.bound(&query, false)?..self.bound(&query, true)? {
                let entry = self.entry(position)?;
                // Custom rules own the index after the packs.
                if entry.owner < self.metadata.packs.len() {
                    continue;
                }
                let rule: Rule = serde_json::from_slice(&self.bytes[entry.key_end..entry.end])
                    .map_err(|_| Error::Syntax)?;
                let named = if domain == "mcp" {
                    &rule.conditions
                } else if rule.conditions["input"]["kind"] == "mcp" {
                    &rule.conditions["input"]
                } else {
                    continue;
                };
                if selectors::matches(&named["tool"], tool, self)?
                    && server.map_or(Ok(true), |server| {
                        selectors::matches(&named["server"], server, self)
                    })?
                    && !super::expired(&rule)?
                {
                    let unmet = rule.on_unmet.as_ref().map(|unmet| unmet.decision);
                    strictest = strictest.max(Some(rule.decision)).max(unmet);
                }
            }
        }
        Ok(strictest)
    }

    pub(crate) fn resolve_mcp(
        &self,
        server: &str,
        connections: &Connections,
        source: &str,
        revision: &str,
    ) -> Result<ResolvedMcp, Error> {
        if connections.len() > 128 {
            return Err(Error::Limit);
        }
        let mut resolved = ResolvedMcp {
            revision: revision.into(),
            project_id: None,
            server: server.into(),
            connection: connections
                .get(server)
                .filter(|c| c.enabled && !c.agents.is_empty())
                .cloned(),
            source: source.into(),
            connection_digest: None,
            matches: vec![],
            bindings: vec![BTreeMap::new(); self.metadata.packs.len()],
        };
        // Serialize each observed transport once, independently of pack count.
        let transports = connections
            .iter()
            .filter(|(_, c)| c.enabled && !c.agents.is_empty())
            .map(|(id, c)| {
                Ok((
                    id,
                    c,
                    serde_json::to_value(&c.transport).map_err(|_| Error::Syntax)?,
                ))
            })
            .collect::<Result<Vec<_>, Error>>()?;
        if let Some((_, _, transport)) = transports.iter().find(|(id, _, _)| id.as_str() == server)
        {
            resolved.connection_digest =
                Some(crate::json::fingerprint(transport).map_err(|_| Error::Syntax)?);
        }
        let memo = crate::policy::rules::patterns::Memo::new(self, &|| Ok(()));
        for (owner, pack) in self.metadata.packs.iter().enumerate() {
            for (name, integration) in &pack.document.mcp_integrations {
                for (id, connection, transport) in &transports {
                    if connection
                        .packs
                        .get(&pack.document.id)
                        .is_some_and(|selected| selected != name)
                        || transport["type"] != integration.transport
                        || selectors::fields_match(&integration.fields, transport, &memo)?.is_some()
                    {
                        continue;
                    }
                    resolved.bindings[owner]
                        .entry(name.clone())
                        .or_default()
                        .push((*id).clone());
                    if id.as_str() != server {
                        continue;
                    }
                    let current = resolved
                        .connection
                        .as_mut()
                        .expect("enabled current connection");
                    merge(&mut current.command_fields, &integration.command_fields)?;
                    merge(&mut current.effective_fields, &integration.effective_fields)?;
                    resolved.matches.push(McpMatch {
                        pack: pack.document.id.clone(),
                        version: pack.document.version.clone(),
                        integration: name.clone(),
                    });
                }
            }
        }
        Ok(resolved)
    }
}

fn merge<T: Clone + PartialEq>(
    target: &mut BTreeMap<String, T>,
    source: &BTreeMap<String, T>,
) -> Result<(), Error> {
    for (name, value) in source {
        if target.get(name).is_some_and(|existing| existing != value) {
            return Err(Error::Contract(
                "conflicting automatically matched MCP field mappings",
            ));
        }
        target.insert(name.clone(), value.clone());
    }
    Ok(())
}
