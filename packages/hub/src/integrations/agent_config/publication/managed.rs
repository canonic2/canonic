//! Plan route generations alongside the native entries that use them.

use super::{
    Desired, Effective, EntryKey, Error, Receipt, Receipts, Result, catalog, is_server_entry,
};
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

/// Sets the generation on a receipt's workspace catalog grant and address
/// approval for comparison. The caller works on a copy because checkout
/// clients must use that checkout's own generation. Returns `None` if the
/// receipt and address lack a matching grant and approval.
pub(super) fn set_generation(receipt: &mut Receipt, generation: &str) -> Option<()> {
    use workspace_mcp::catalog::{Address, PREFIX as CATALOG};
    let grant = receipt.managed_grant.as_mut()?;
    let (prefix, encoded) = receipt.value["url"].as_str()?.rsplit_once(CATALOG)?;
    let mut address: Address = workspace_mcp::unpack(encoded).ok()?;
    let approval = address.approval.as_mut()?;
    if approval.generation != grant.generation {
        return None;
    }
    approval.generation = generation.into();
    let url = format!("{prefix}{CATALOG}{}", workspace_mcp::pack(&address).ok()?);
    grant.generation = generation.into();
    receipt.value["url"] = json!(url);
    Some(())
}

/// Clears what each folder derives for itself from a receipt's managed grant:
/// its generation, and for a route the locator of the receipts approving it.
/// Everything else in the address and grant stays for comparison. Returns
/// `None`, leaving the receipt as it was, if its address carries no locator
/// for the grant's generation.
pub(super) fn detach(receipt: &mut Receipt) -> Option<()> {
    if set_generation(receipt, "").is_some() {
        return Some(());
    }
    let grant = receipt.managed_grant.as_mut()?;
    let url = receipt.value["url"].as_str()?;
    let marker = format!("/{PREFIX}");
    let (start, end, detached) = if let Ok(address) = Address::from_url(url) {
        // A login route follows the OAuth client in the passthrough
        // address, and a client ID may itself be spelled like the prefix.
        let encoded = address.managed?;
        let start = url.find(&format!("{marker}{encoded}/"))? + marker.len();
        let detached = Route::detached(&encoded, &grant.generation)?;
        (start, start + encoded.len(), detached)
    } else {
        url.match_indices(&marker).find_map(|(at, _)| {
            let start = at + marker.len();
            let end = url[start..]
                .find('/')
                .map_or(url.len(), |length| start + length);
            Route::detached(&url[start..end], &grant.generation).map(|route| (start, end, route))
        })?
    };
    receipt.value["url"] = json!(format!("{}{detached}{}", &url[..start], &url[end..]));
    grant.generation.clear();
    Some(())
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

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;

    fn address(generation: &str, exposure: Option<&[&str]>) -> Value {
        let mut address = json!({
            "server": "acme-db",
            "route": {"owner": "hub", "route": "db", "path": "/mcp", "catalog": true},
            "approval": {"entry": digest(b"entry"), "generation": generation},
        });
        if let Some(exposure) = exposure {
            address["exposure"] = json!(exposure);
        }
        address
    }

    fn receipt(grant: &str, approval: Option<Value>) -> Receipt {
        let url = approval.map_or_else(
            || "http://127.0.0.1:1/mcp".to_owned(),
            |address| {
                let packed = workspace_mcp::pack(&address).unwrap();
                format!(
                    "http://127.0.0.1:1/{}{packed}",
                    workspace_mcp::catalog::PREFIX
                )
            },
        );
        serde_json::from_value(json!({
            "destination": ".codex/config.toml",
            "format": "toml",
            "key": ["mcp_servers", "acme-db"],
            "alias": "acme-db",
            "server": "acme-db",
            "surfaces": ["codex"],
            "value": {"url": url},
            "identity": "identity",
            "catalog": "catalog",
            "managed_grant": {
                "generation": grant,
                "approved": {"list_tables": "hash"},
                "default_allow": false,
                "exceptions": [],
            },
            "operation": grant,
        }))
        .unwrap()
    }

    #[test]
    fn only_the_grant_generation_is_moved_and_everything_else_still_compares() {
        let project = receipt("a", Some(address("a", None)));
        let mut checkout = receipt("b", Some(address("b", None)));
        let mut widened = checkout.clone();
        set_generation(&mut checkout, "a").unwrap();
        checkout.operation.clone_from(&project.operation);
        assert_eq!(checkout, project);

        // Other parts of the address and grant still have to match.
        let mut exposed = receipt("b", Some(address("b", Some(&["list_tables"]))));
        set_generation(&mut exposed, "a").unwrap();
        assert_ne!(exposed.value, project.value);
        widened.managed_grant.as_mut().unwrap().default_allow = true;
        set_generation(&mut widened, "a").unwrap();
        assert_ne!(widened.managed_grant, project.managed_grant);
    }

    #[test]
    fn entries_that_cannot_carry_the_generation_never_match() {
        // Not a workspace catalog address.
        assert!(set_generation(&mut receipt("b", None), "a").is_none());
        // An address without an approval.
        let mut bare = address("b", None);
        bare.as_object_mut().unwrap().remove("approval");
        assert!(set_generation(&mut receipt("b", Some(bare)), "a").is_none());
        // An address approving another generation than its grant.
        assert!(set_generation(&mut receipt("b", Some(address("c", None))), "a").is_none());
        // No managed grant at all.
        let mut ungranted = receipt("b", Some(address("b", None)));
        ungranted.managed_grant = None;
        assert!(set_generation(&mut ungranted, "a").is_none());
    }

    const GENERATION_A: &str = "00000000-0000-4000-8000-00000000000a";
    const GENERATION_B: &str = "00000000-0000-4000-8000-00000000000b";

    /// A route receipt published in `root` whose locator names `located`.
    fn route_receipt(
        root: &str,
        scope: crate::integrations::agent_config::layout::Scope,
        entry: &str,
        grant: &str,
        located: &str,
    ) -> Receipt {
        use crate::integrations::agent_config::layout::Root;
        let mut receipt = receipt(grant, None);
        let mut locator = receipt.managed_grant.clone().unwrap();
        locator.generation = located.into();
        let route = Route::new(&Root::new(root.into(), scope), entry, &locator);
        receipt.value["url"] = json!(format!(
            "http://127.0.0.1:1/{PREFIX}{}/mcp",
            workspace_mcp::pack(&route).unwrap()
        ));
        receipt
    }

    /// Only the receipts locator's folder and generation are another folder's
    /// own; scope, entry and the grant still compare.
    #[test]
    fn detaching_a_route_keeps_everything_but_the_locator() {
        use crate::integrations::agent_config::layout::Scope::{Project, User};
        let detached = |mut receipt: Receipt| {
            detach(&mut receipt).unwrap();
            receipt.operation.clear();
            receipt
        };
        let project = detached(route_receipt(
            "/acme",
            Project,
            "e",
            GENERATION_A,
            GENERATION_A,
        ));
        let checkout = route_receipt("/acme-a", Project, "e", GENERATION_B, GENERATION_B);
        assert_eq!(detached(checkout.clone()), project);

        let other_entry = route_receipt("/acme-a", Project, "f", GENERATION_B, GENERATION_B);
        assert_ne!(detached(other_entry), project);
        let user = route_receipt("/acme-a", User, "e", GENERATION_B, GENERATION_B);
        assert_ne!(detached(user), project);
        let mut widened = checkout;
        widened.managed_grant.as_mut().unwrap().default_allow = true;
        assert_ne!(detached(widened), project);

        // A locator naming another generation than its grant is not portable.
        let mut stale = route_receipt("/acme-a", Project, "e", GENERATION_B, GENERATION_A);
        let before = stale.clone();
        assert!(detach(&mut stale).is_none());
        assert_eq!(stale, before);
    }

    /// A Hub login route sits in the passthrough address after the OAuth
    /// client, which may itself be spelled like the route prefix.
    #[test]
    fn detaching_a_login_route_finds_its_locator_after_any_client_id() {
        use crate::integrations::agent_config::layout::{Root, Scope::Project};
        let login = |root: &str, generation: &str, client: &str| {
            let mut receipt = receipt(generation, None);
            let grant = receipt.managed_grant.clone().unwrap();
            let route = Route::new(&Root::new(root.into(), Project), "e", &grant);
            let mut address = Address::new(
                Some("3f9c2a7e-5b1d-4e8a-9c64-0d2f71b8a913"),
                "https://mcp.example.com/mcp",
            )
            .unwrap()
            .with_client(client)
            .unwrap();
            address.managed = Some(workspace_mcp::pack(&route).unwrap());
            receipt.value["url"] = json!(address.url(1));
            detach(&mut receipt).unwrap();
            receipt.operation.clear();
            receipt
        };
        for client in ["acme-client", "g", "g.g"] {
            assert_eq!(
                login("/acme-a", GENERATION_B, client),
                login("/acme", GENERATION_A, client),
                "{client}"
            );
        }
    }
}
