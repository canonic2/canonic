//! Plan route generations alongside the native entries that use them.

use super::{
    Desired, Effective, EntryKey, Error, Receipt, Receipts, Result, catalog, is_server_entry,
};
use crate::{
    integrations::{
        agent_config::{
            layout::Root,
            managed_catalog::{Grant, PREFIX, Route},
            model::{Auth, Authority, Connection, Decision, DefaultDecision, Http, HttpUrl},
            resolve::Server,
        },
        mcp_auth::passthrough::Address,
        workspace_mcp,
    },
    interface::hash::digest,
};
use serde_json::json;
use std::{
    collections::{BTreeMap, BTreeSet, btree_map::Entry},
    path::PathBuf,
};

#[derive(Default)]
pub(super) struct Managed {
    pub(super) grants: BTreeMap<EntryKey, Grant>,
    pub(super) review: bool,
    /// Pause records, relative to the root, for new generations that replace
    /// a paused one. Publication writes them before the receipts name the
    /// new generation, so the relay never sees it unpaused.
    pub(super) pauses: BTreeMap<PathBuf, Vec<u8>>,
}

/// Approved tool fingerprints and the captured bytes used to derive them.
/// Without a usable catalog, the entry is published as written without a guard.
fn evidence<'a>(
    root: &Root,
    server: &Server,
    inputs: &'a mut BTreeMap<PathBuf, Option<Vec<u8>>>,
    notices: &mut BTreeSet<String>,
) -> Option<(BTreeMap<String, String>, &'a [u8])> {
    let unguarded = |notices: &mut BTreeSet<String>, error: &dyn std::fmt::Display| {
        notices.insert(format!(
            "{}: managed MCP approvals are not guarded against catalog drift: {error}",
            server.id
        ));
    };
    let input = match inputs.entry(catalog::path(root, &server.id)) {
        Entry::Occupied(input) => input.into_mut(),
        // Catalog evidence is optional and never blocks publication. An
        // unsafe file (linked, oversized, not regular) is still never
        // followed or read; it only counts as no evidence. It is left out of
        // the inputs, so apply does not refuse when the file stays unsafe.
        Entry::Vacant(input) => match catalog::read(root, input.key()) {
            Ok(bytes) => input.insert(bytes),
            Err(error) => {
                unguarded(notices, &error);
                return None;
            }
        },
    };
    let bytes = input.as_deref()?;
    match catalog::decode(bytes).and_then(|catalog| catalog.approved_tools(root, server)) {
        Ok(approved) => Some((approved, bytes)),
        Err(error) => {
            unguarded(notices, &error);
            None
        }
    }
}

/// Dropping an existing guard, possibly a paused one, resumes its approvals
/// without drift checks, even when the YAML and native permissions are
/// unchanged, so the review must ask first.
fn lose_guard(
    managed: &mut Managed,
    notices: &mut BTreeSet<String>,
    root: &Root,
    entry: &str,
    server: &Server,
    previous: &Grant,
    reason: &str,
) {
    managed.review = true;
    notices.insert(format!(
        "{}: managed MCP approvals lose their catalog drift guard because {reason}. {}",
        server.id,
        Route::new(root, entry, previous).recovery(&server.id)
    ));
}

/// A refreshed catalog that no longer lists some tools the previous grant
/// guarded shrinks the guard while the YAML and native permissions stay the
/// same. Those tools keep their published Allow but lose drift checks, which
/// is the same loss `lose_guard` reviews for the whole route, so it asks too.
/// Without this, `--yes` and routine setup would drop the guard silently.
fn shrink_guard(
    managed: &mut Managed,
    notices: &mut BTreeSet<String>,
    server: &Server,
    previous: &Grant,
    grant: &Grant,
) {
    if grant.default_allow {
        // A whole-server grant still covers tools absent from the catalog.
        return;
    }
    let dropped = previous
        .approved
        .keys()
        .filter(|name| !grant.approved.contains_key(*name))
        .filter(|name| {
            server
                .permissions
                .tools
                .get(*name)
                .is_some_and(|decision| decision.value == Decision::Allow)
        })
        .count();
    if dropped == 0 {
        return;
    }
    managed.review = true;
    let (tools, verb, pronoun) = if dropped == 1 {
        ("tool", "loses its", "it")
    } else {
        ("tools", "lose their", "them")
    };
    notices.insert(format!(
        "{}: {dropped} allowed {tools} {verb} catalog drift guard because the recorded catalog no longer lists {pronoun}",
        server.id
    ));
}

/// The server and connection of a native entry Hub forwards (a Hub OAuth
/// login or a workspace route) whose definition allows at least one tool on
/// that entry's agents. Only these can carry a managed grant.
fn guardable<'a>(effective: &'a Effective, item: &Desired) -> Option<(&'a Server, &'a Http)> {
    // Skill entries name no server.
    let server = effective.servers.get(&item.server)?;
    let Connection::Http(http) = &server.connection else {
        return None;
    };
    let permissions = &server.permissions;
    let forwarded =
        matches!(http.auth, Auth::HubOAuth { .. }) || matches!(http.url, HttpUrl::Route(_));
    let allows = permissions.default.value == DefaultDecision::Allow
        || permissions
            .tools
            .values()
            .any(|decision| decision.value == Decision::Allow);
    (forwarded
        && allows
        && is_server_entry(item, &effective.snapshot.root)
        && permissions
            .agents
            .as_ref()
            .is_none_or(|agents| agents.iter().any(|agent| item.surfaces.contains(agent))))
    .then_some((server, http))
}

pub(super) fn bind(
    effective: &Effective,
    desired: &mut BTreeMap<EntryKey, Desired>,
    receipts: &Receipts,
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
        let Some((server, http)) = guardable(effective, item) else {
            continue;
        };
        let oauth = matches!(http.auth, Auth::HubOAuth { .. });
        let default_allow = server.permissions.default.value == DefaultDecision::Allow;
        let entry = key.id();
        let previous = receipts
            .entries
            .get(&entry)
            .and_then(|receipt| receipt.managed_grant.as_ref());
        let found = match evidence(root, server, inputs, notices) {
            Some((approved, _)) if !default_allow && approved.is_empty() => {
                Err("the recorded catalog lists none of the allowed tools")
            }
            Some(found) => Ok(found),
            None => Err("no usable catalog is recorded"),
        };
        let (approved, recorded) = match found {
            Ok(found) => found,
            Err(reason) => {
                if let Some(previous) = previous {
                    lose_guard(
                        &mut managed,
                        notices,
                        root,
                        &entry,
                        server,
                        previous,
                        reason,
                    );
                }
                continue;
            }
        };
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
        if let Some(receipt) = receipts.entries.get(&entry)
            && let Some(previous) = &receipt.managed_grant
        {
            shrink_guard(&mut managed, notices, server, previous, &grant);
            let unchanged = receipt.identity == item.identity
                && previous.approved == grant.approved
                && previous.default_allow == grant.default_allow
                && previous.exceptions == grant.exceptions;
            let previous_route = Route::new(root, &entry, previous);
            let revoked = previous_route.revocation().map_err(Error::Other)?;
            if let Some(observed) = &revoked {
                if observed == digest(recorded).as_bytes() {
                    notices.insert(format!(
                        "{}: managed MCP approvals are paused after catalog drift. {}",
                        server.id,
                        previous_route.recovery(&server.id)
                    ));
                    if unchanged {
                        grant.generation.clone_from(&previous.generation);
                    } else {
                        // A changed grant never reuses the paused generation:
                        // the relay checks the pause only for tools the
                        // current grant covers, so an agent still on the old
                        // URL could call a tool the new grant no longer
                        // allows. The new generation retires the old URL and
                        // starts paused on the same catalog evidence.
                        let route = Route::new(root, &entry, &grant);
                        managed.pauses.insert(route.marker(), observed.clone());
                    }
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
