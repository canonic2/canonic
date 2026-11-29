//! Selects portable credential IDs and the legacy default shared by a project's
//! linked workspaces. Explicit source IDs never depend on publication history.

use super::{bridge_ids, bridge_project, state};
use crate::integrations::agent_config::{
    Error, Result, discovery,
    layout::{Root, Scope},
    model::{Connection, CredentialScope},
    resolve::{self, Effective},
    sources::Snapshot,
};
use crate::integrations::mcp_config::bridge::{self, BridgeArgs};
use serde_json::Value;
use std::collections::BTreeSet;

pub(super) fn explicit(effective: &Effective, server: &str) -> bool {
    effective.servers.get(server).is_some_and(|server| {
        matches!(&server.connection, Connection::Http(http)
            if http.auth.credential().is_some_and(|credential| credential.id.is_some()))
    })
}

/// Ignore explicitly named credentials when selecting a legacy default. They
/// may intentionally use different accounts for the same remote server.
fn default_ids(
    root: &Root,
    receipts: &state::Receipts,
    effective: &Effective,
) -> Result<BTreeSet<String>> {
    let mut excluded = BTreeSet::new();
    for server in effective
        .servers
        .values()
        .filter(|server| explicit(effective, &server.id))
    {
        for host in ["claude", "codex"] {
            excluded.insert((host.to_owned(), server.alias(host).to_owned()));
        }
    }
    let mut ids = BTreeSet::new();
    for receipt in receipts.entries.values() {
        if explicit(effective, &receipt.server) || !effective.servers.contains_key(&receipt.server)
        {
            let host = match receipt.destination.as_str() {
                ".mcp.json" => Some("claude"),
                ".codex/config.toml" => Some("codex"),
                _ => None,
            };
            if let Some(host) = host {
                excluded.insert((host.to_owned(), receipt.alias.clone()));
            }
        } else if let Some(id) =
            BridgeArgs::from_entry(&receipt.value).and_then(|args| args.project_id)
        {
            ids.insert(id);
        }
    }
    ids.extend(
        bridge::project_ids_matching(&root.path, |client, alias| {
            !excluded.contains(&(client.name().to_owned(), alias.to_owned()))
        })
        .map_err(Error::Other)?,
    );
    Ok(ids)
}

pub(super) struct ProjectEvidence {
    pub(super) root: Root,
    pub(super) ids: BTreeSet<String>,
    pub(super) snapshot: Option<Snapshot>,
}

pub(super) fn default_project(
    effective: &Effective,
    receipts: &state::Receipts,
) -> Result<(Option<String>, Option<ProjectEvidence>)> {
    let needs_default = effective.servers.values().any(|server| {
        matches!(&server.connection, Connection::Http(http) if http.auth.credential()
            .is_some_and(|credential| credential.scope == CredentialScope::Project && credential.id.is_none()))
    });
    if !needs_default {
        return Ok((None, None));
    }
    let root = &effective.snapshot.root;
    let project = crate::workspaces::project::linked(&root.path)
        .map_err(|error| Error::Other(anyhow::anyhow!("{}", error.message)))?;
    if let Some(project) = project {
        let mut project = Root::new(project, Scope::Project);
        // Main may use a different source layout from the checkout.
        if project.path.join(&root.source).join("config.yml").exists() {
            project.source.clone_from(&root.source);
        } else if let discovery::State::Configured(source) = discovery::classify(&project.path)? {
            project.source = source;
        }
        let (_, receipts) = state::receipts(&project)?;
        let ids_before = bridge_ids(&project, &receipts)?;
        let snapshot = project
            .path
            .join(project.config())
            .exists()
            .then(|| Snapshot::capture(&project))
            .transpose()?;
        let ids = if let Some(snapshot) = &snapshot {
            default_ids(&project, &receipts, &resolve::resolve(snapshot.clone())?)?
        } else {
            ids_before.clone()
        };
        if ids.is_empty() {
            return Err(Error::OwnershipConflict(
                "The linked project has no shared MCP credential ID; set connection.auth.credential.id in the shared definition or run hub setup in the main project first".into(),
            ));
        }
        return Ok((
            Some(bridge_project(&ids)?),
            Some(ProjectEvidence {
                root: project,
                ids: ids_before,
                snapshot,
            }),
        ));
    }
    Ok((
        Some(bridge_project(&default_ids(root, receipts, effective)?)?),
        None,
    ))
}

/// Adoption may reconcile an old project ID, but never unrelated native edits.
pub(super) fn identity_drift(owned: &Value, current: &Value) -> bool {
    let Some(mut current_args) = BridgeArgs::from_entry(current) else {
        return false;
    };
    let Some(owned_args) = BridgeArgs::from_entry(owned) else {
        return false;
    };
    if current_args.project_id.is_none() || owned_args.project_id.is_none() {
        return false;
    }
    current_args.project_id.clone_from(&owned_args.project_id);
    let mut normalized = current.clone();
    normalized["url"] = owned["url"].clone();
    current_args == owned_args && normalized == *owned
}
