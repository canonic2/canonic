//! A managed route names the exact publication receipt that approved it.
//! Observations can revoke that generation. Only reviewed setup can replace it.

use super::{
    catalog,
    layout::{PROJECT_STATE, Root, Scope},
    publication::state,
};
use crate::{integrations::mcp_project, interface::hash::digest};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
};

pub(crate) const PREFIX: &str = "g/";

/// The identity of a pre-generation address. Journal records identify an
/// address, never a filesystem destination.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum LegacyAddress {
    OAuth(String),
    Workspace(String),
}

impl LegacyAddress {
    pub(crate) fn workspace(route: &super::model::RouteReference) -> Self {
        Self::Workspace(format!("{}\0{}", route.route, route.path))
    }

    fn marker(&self) -> PathBuf {
        let (state, identity) = match self {
            Self::OAuth(target) => ("state", target),
            Self::Workspace(target) => (PROJECT_STATE, target),
        };
        Path::new(state)
            .join("retired-mcp-routes")
            .join(digest(identity.as_bytes()))
    }

    pub(crate) fn retired(&self, root: &Path) -> anyhow::Result<bool> {
        Ok(mcp_project::read_bounded(root, &self.marker(), 1)?.is_some())
    }

    pub(crate) fn retire(&self, root: &Path) -> anyhow::Result<()> {
        if matches!(self, Self::OAuth(_)) {
            use crate::integrations::mcp_auth::{Home, Overrides};

            let home = Home::locate(&Overrides {
                user_dir: Some(root.to_owned()),
                ..Overrides::default()
            })?;
            home.private_dir(home.dir())?;
        }
        match mcp_project::publish_bounded(root, &self.marker(), b"1", false, 1) {
            // Two checkouts can independently finish setup for the same
            // legacy address. Either writer's identical record suffices.
            Err(_) if self.retired(root).unwrap_or(false) => Ok(()),
            result => result,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Route {
    root: PathBuf,
    scope: Scope,
    entry: String,
    generation: String,
}

/// Only native allowances are subject to this guard. Ask and Deny remain
/// decisions of the native host even when the bridge has observed drift.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Grant {
    pub(crate) generation: String,
    pub(crate) approved: BTreeMap<String, String>,
    pub(crate) default_allow: bool,
    pub(crate) exceptions: BTreeSet<String>,
}

impl Route {
    pub(crate) fn new(root: &Root, entry: &str, grant: &Grant) -> Self {
        Self {
            root: root.path.clone(),
            scope: root.scope,
            entry: entry.into(),
            generation: grant.generation.clone(),
        }
    }

    pub(crate) fn decode(encoded: &str) -> Option<Self> {
        if encoded.len() > 8192 {
            return None;
        }
        let route: Self = crate::integrations::workspace_mcp::unpack(encoded).ok()?;
        (route.root.is_absolute()
            && route.entry.len() <= 4096
            && crate::integrations::mcp_auth::valid_project_id(&route.generation))
        .then_some(route)
    }

    /// The encoded route with its folder and generation cleared, which is
    /// what stays the same when another folder publishes the same grant.
    /// `None` unless `encoded` is a valid route for `generation`.
    pub(crate) fn detached(encoded: &str, generation: &str) -> Option<String> {
        let mut route = Self::decode(encoded).filter(|route| route.generation == generation)?;
        route.root = PathBuf::new();
        route.generation = String::new();
        crate::integrations::workspace_mcp::pack(&route).ok()
    }

    fn root(&self) -> Root {
        Root::new(self.root.clone(), self.scope)
    }

    pub(crate) fn belongs_to(&self, checkout: &Path) -> bool {
        self.scope == Scope::Project && self.root == checkout
    }

    pub(crate) fn scope_flag(&self) -> &'static str {
        match self.scope {
            Scope::Project => "",
            Scope::User => " --scope user",
        }
    }

    pub(crate) fn recovery(&self, server: &str) -> String {
        let scope = self.scope_flag();
        format!(
            "Record a fresh catalog with `hub mcp catalog import {server}{scope} --from FILE`, review it with `hub setup{scope} --server {server}`, and reconnect this server."
        )
    }

    pub(crate) fn marker(&self) -> PathBuf {
        let name = digest(format!("{}\0{}", self.entry, self.generation).as_bytes());
        self.root().state().join("catalog-drift").join(name)
    }

    pub(crate) fn marker_location(&self) -> PathBuf {
        self.root.join(self.marker())
    }

    /// Check acceptance after the journal has finished publishing the route.
    /// This also refuses stale native clients after a republish or withdrawal.
    pub(crate) fn accepted(&self, target: &str) -> anyhow::Result<(String, Grant)> {
        let (_, mut receipts) = state::receipts(&self.root())?;
        let receipt = receipts.entries.remove(&self.entry);
        receipt
            .filter(|receipt| accepts_target(&receipt.value, target))
            .and_then(|receipt| Some((receipt.server, receipt.managed_grant?)))
            .filter(|(_, grant)| grant.generation == self.generation)
            .ok_or_else(|| anyhow::anyhow!("Managed MCP route generation is no longer current"))
    }

    pub(crate) fn revoked(&self) -> anyhow::Result<bool> {
        Ok(self.revocation()?.is_some())
    }

    pub(crate) fn revocation(&self) -> anyhow::Result<Option<Vec<u8>>> {
        let marker = mcp_project::read_bounded(&self.root, &self.marker(), 64)?;
        anyhow::ensure!(marker.as_ref().is_none_or(|digest| digest.len() == 64 && digest.iter().all(u8::is_ascii_hexdigit)), "Invalid MCP catalog revocation record");
        Ok(marker)
    }

    pub(crate) fn revoke(&self, server: &str) -> anyhow::Result<()> {
        if self.revoked()? {
            return Ok(());
        }
        anyhow::ensure!(
            super::layout::valid_id(server),
            "Invalid managed MCP server ID"
        );
        let root = self.root();
        let evidence = catalog::read(&root, &catalog::path(&root, server))?;
        let fingerprint = digest(evidence.as_deref().unwrap_or_default());
        mcp_project::publish_bounded(
            &self.root,
            &self.marker(),
            fingerprint.as_bytes(),
            false,
            64,
        )
    }
}

/// Whether a published entry, an HTTP entry or a relay entry, reaches `target`.
pub(crate) fn accepts_target(value: &Value, target: &str) -> bool {
    crate::integrations::mcp_config::bridge::BridgeArgs::entry_address(value).is_some_and(|url| {
        url::Url::parse(url).is_ok_and(|url| &url[url::Position::BeforePath..] == target)
    })
}

impl Grant {
    /// An empty exact grant binds only the route generation. Default-Allow
    /// can be guarded even when the upstream reported an empty catalog.
    pub(crate) fn guarded(&self) -> bool {
        self.default_allow || !self.approved.is_empty()
    }

    pub(crate) fn covers(&self, name: &str) -> bool {
        (self.default_allow && !self.exceptions.contains(name)) || self.approved.contains_key(name)
    }

    pub(crate) fn observe_tool(&self, tool: &Value) -> Option<String> {
        let (name, hash) = catalog::fingerprint(tool.clone())?;
        (!self.covers(&name) || self.approved.get(&name) == Some(&hash)).then_some(name)
    }
}
