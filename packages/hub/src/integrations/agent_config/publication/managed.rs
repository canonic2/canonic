//! Plan route generations alongside the native entries that use them.

use super::{Desired, Effective, EntryKey, Error, Receipts, Result, catalog, is_server_entry};
use crate::{
    integrations::{
        agent_config::{
            managed_catalog::{Grant, PREFIX, Route},
            model::{Auth, Authority, Connection, Decision, DefaultDecision, HttpUrl},
            permissions,
        },
        mcp_auth::passthrough::Address,
        workspace_mcp,
    },
    interface::hash::digest,
};
use serde_json::json;
use std::{
    collections::{BTreeMap, BTreeSet},
    path::PathBuf,
};

#[derive(Default)]
pub(super) struct Managed {
    pub(super) grants: BTreeMap<EntryKey, Grant>,
    pub(super) review: bool,
}

pub(super) fn bind(
    effective: &Effective,
    desired: &mut BTreeMap<EntryKey, Desired>,
    receipts: &Receipts,
    evidence: &BTreeMap<String, BTreeMap<String, String>>,
    operation: &str,
    inputs: &mut BTreeMap<PathBuf, Option<Vec<u8>>>,
    notices: &mut BTreeSet<String>,
) -> Result<Managed> {
    let root = &effective.snapshot.root;
    let mut managed = Managed::default();
    if effective.authority.requested != Authority::Hub {
        return Ok(managed);
    }
    for (key, item) in desired {
        let Some(names) = evidence.get(&item.server) else {
            continue;
        };
        let server = &effective.servers[&item.server];
        let Connection::Http(http) = &server.connection else {
            continue;
        };
        let oauth = matches!(http.auth, Auth::HubOAuth { .. });
        if (!oauth && !matches!(http.url, HttpUrl::Route(_)))
            || !is_server_entry(item, root)
            || server
                .permissions
                .agents
                .as_ref()
                .is_some_and(|agents| !agents.iter().any(|agent| item.surfaces.contains(agent)))
        {
            continue;
        }
        let default_allow = server.permissions.default.value == DefaultDecision::Allow;
        let approved: BTreeMap<_, _> = names
            .iter()
            .filter(|(name, _)| permissions::decision(server, name) == Decision::Allow)
            .map(|(name, hash)| (name.clone(), hash.clone()))
            .collect();
        if !default_allow && approved.is_empty() {
            continue;
        }
        let mut grant = Grant {
            generation: operation.into(),
            approved,
            default_allow,
            exceptions: server
                .permissions
                .tools
                .iter()
                .filter(|(_, decision)| default_allow && decision.value != Decision::Allow)
                .map(|(name, _)| name.clone())
                .collect(),
        };
        let entry = key.id();
        if let Some(receipt) = receipts.entries.get(&entry)
            && let Some(previous) = &receipt.managed_grant
        {
            let unchanged = receipt.identity == item.identity
                && previous.approved == grant.approved
                && previous.default_allow == grant.default_allow
                && previous.exceptions == grant.exceptions;
            let previous_route = Route::new(root, &entry, previous);
            let revoked = previous_route.revocation().map_err(Error::Other)?;
            if let Some(observed) = &revoked {
                let recorded = inputs[&catalog::path(root, &server.id)].as_deref();
                if observed == digest(recorded.unwrap_or_default()).as_bytes() {
                    let message = format!(
                        "{}: managed MCP approvals are paused after catalog drift. {}",
                        server.id,
                        previous_route.recovery(&server.id)
                    );
                    if !unchanged {
                        return Err(Error::Stale(message));
                    }
                    notices.insert(message);
                    grant.generation.clone_from(&previous.generation);
                } else {
                    managed.review = true;
                    notices.insert(format!(
                        "{}: review the refreshed catalog to resume managed MCP approvals",
                        server.id
                    ));
                }
            } else if unchanged {
                grant.generation.clone_from(&previous.generation);
            }
            inputs.insert(previous_route.marker(), revoked);
        }

        let route = Route::new(root, &entry, &grant);
        if matches!(&http.url, HttpUrl::Route(workspace) if workspace.catalog) {
            bind_workspace_catalog(item, &entry, &grant)?;
        } else {
            bind_url(item, &route, oauth)?;
        }
        managed.grants.insert(key.clone(), grant);
    }
    Ok(managed)
}

fn bind_workspace_catalog(item: &mut Desired, entry: &str, grant: &Grant) -> Result<()> {
    use workspace_mcp::catalog::{Address, Approval, PREFIX as CATALOG};
    let url = item.value["url"].as_str().expect("projected workspace URL");
    let (prefix, encoded) = url.rsplit_once(CATALOG).expect("projected catalog address");
    let mut address: Address = workspace_mcp::unpack(encoded).map_err(Error::Other)?;
    address.approval = Some(Approval {
        entry: digest(entry.as_bytes()),
        generation: grant.generation.clone(),
    });
    let encoded = workspace_mcp::pack(&address).map_err(Error::Other)?;
    item.value["url"] = json!(format!("{prefix}{CATALOG}{encoded}"));
    Ok(())
}

fn bind_url(item: &mut Desired, route: &Route, oauth: bool) -> Result<()> {
    let encoded = workspace_mcp::pack(route).map_err(Error::Other)?;
    if Route::decode(&encoded).is_none() {
        return Err(Error::CapabilityUnavailable(format!(
            "{}: managed MCP route locator exceeds its path limit",
            item.server
        )));
    }
    let url = item.value["url"].as_str().expect("projected HTTP URL");
    // Retain only the original entry in the review. The locator includes
    // the absolute location of the developer's private receipts.
    if item.review.is_none() {
        item.review = Some(item.value.clone());
    }
    item.value["url"] = json!(if oauth {
        let mut address = Address::from_url(url).map_err(Error::Other)?;
        address.managed = Some(encoded);
        address.url(crate::integrations::mcp_config::bridge::PORT)
    } else {
        let url = url::Url::parse(url).map_err(|error| Error::Other(error.into()))?;
        format!(
            "{}/{PREFIX}{encoded}{}",
            &url[..url::Position::BeforePath],
            &url[url::Position::BeforePath..]
        )
    });
    Ok(())
}
