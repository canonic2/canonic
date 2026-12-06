//! Hub's one catalog of agent host surfaces: their native configuration files,
//! MCP entry encodings and capability evidence. Own-server setup, third-party
//! publication and setup detection all read this catalog; it is compiled into
//! the binary and never changes from network or documentation refreshes.

mod entries;
mod surfaces;

pub(crate) use crate::integrations::hosts::entries::{
    EntryError, NativeConnection, NativeEnv, NativeOAuth, entry,
};
pub(crate) use crate::integrations::hosts::surfaces::{SURFACES, project_note};

use serde::Serialize;

/// The catalog revision bound into candidates and receipts. Change it whenever
/// a destination, encoding or capability claim changes.
pub(crate) const REVISION: &str = "2026-11-24.2";

pub(crate) use canonic_agent_kit::Format;

/// Where a registration is written.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Scope {
    Project,
    User,
}

/// A capability Hub may rely on when projecting a source into a host.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Feature {
    /// Local process servers with literal argv.
    Stdio,
    /// A declared working directory for a stdio server.
    StdioCwd,
    /// Literal environment values for a stdio server.
    StdioEnv,
    /// Environment values read from the launching host at launch time.
    EnvReference,
    /// Streamable HTTP servers.
    Http,
    /// Public HTTP headers on a remote entry.
    HttpHeaders,
    /// The host's own OAuth login for a remote entry, with a public client ID
    /// and loopback callback.
    NativeOAuth,
    /// Hub writes per-tool approvals the host enforces.
    ToolApproval,
    /// Prevent an exact tool invocation on the native MCP route.
    ToolDeny,
    /// Expose only the requested tools from a server.
    ToolExposure,
    /// Command hooks on the host's lifecycle events.
    Hooks,
}

/// Evidence for one positive claim. Kinds are independent: documentation is
/// not host observation, and an adapter is not a fixture.
#[derive(Clone, Copy, Debug, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(crate) enum Evidence {
    /// A dated primary vendor source describes the capability.
    VendorDocumented {
        source: &'static str,
        retrieved: &'static str,
    },
    /// Hub code projects this capability for the host.
    AdapterImplemented,
    /// A named deterministic test exercises the projection.
    FixtureCovered { test: &'static str },
}

/// Whether Hub may rely on a feature for a host, and why.
#[derive(Clone, Copy, Debug, Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub(crate) enum Support {
    Supported { evidence: &'static [Evidence] },
    Unavailable { reason: &'static str },
    Unknown { reason: &'static str },
}

impl Support {
    /// The reason a feature cannot be used, for refusals and pickers.
    pub(crate) fn reason(&self) -> Option<&'static str> {
        match self {
            Self::Supported { .. } => None,
            Self::Unavailable { reason } | Self::Unknown { reason } => Some(reason),
        }
    }
}

/// A native configuration file and the key holding its MCP servers.
#[derive(Clone, Copy, Debug, Serialize)]
pub(crate) struct File {
    /// Relative to the project root or the home folder.
    pub(crate) path: &'static str,
    /// The top-level key holding servers, used literally (it may contain a dot).
    pub(crate) key: &'static str,
    pub(crate) format: Format,
}

/// A registration dialect that requires the developer to establish the host
/// version. An executable name alone cannot establish it.
pub(crate) struct VersionRequirement {
    /// `None` applies to both scopes.
    scope: Option<Scope>,
    reason: &'static str,
}

/// One host surface: a product context with its own configuration and
/// permission routing.
pub(crate) struct Surface {
    pub(crate) id: &'static str,
    pub(crate) name: &'static str,
    /// CLI names detection may look for; empty for editors and ambiguous names.
    pub(crate) executables: &'static [&'static str],
    /// Project registration file, or why automatic project registration is unavailable.
    pub(crate) project: Result<File, &'static str>,
    /// User registration file, before home/XDG overrides, or why it is unavailable.
    pub(crate) user: Result<File, &'static str>,
    /// Other surfaces that read the same project file and server key.
    pub(crate) shares_project_file_with: &'static [&'static str],
    version_requirement: Option<VersionRequirement>,
    capabilities: &'static [(Feature, Support)],
}

const NO_EVIDENCE: Support = Support::Unknown {
    reason: "no reviewed evidence for this host",
};

impl Surface {
    /// The recorded support for `feature`; absent claims are unknown.
    pub(crate) fn support(&self, feature: Feature) -> Support {
        self.capabilities
            .iter()
            .find(|(candidate, _)| *candidate == feature)
            .map_or(NO_EVIDENCE, |(_, support)| *support)
    }

    /// The registration file for `scope`, or why it is unavailable.
    pub(crate) fn file(&self, scope: Scope) -> Result<File, &'static str> {
        match scope {
            Scope::Project => self.project,
            Scope::User => self.user,
        }
    }

    pub(crate) fn version_requirement(&self, scope: Scope) -> Option<&'static str> {
        self.version_requirement
            .as_ref()
            .filter(|requirement| requirement.scope.is_none_or(|only| only == scope))
            .map(|requirement| requirement.reason)
    }

    /// Why PATH detection alone cannot select this surface in this scope.
    pub(crate) fn automatic_refusal(&self, scope: Scope) -> Option<&'static str> {
        self.file(scope)
            .err()
            .or_else(|| self.version_requirement(scope))
    }
}

/// The surface with this exact ID.
pub(crate) fn get(id: &str) -> Option<&'static Surface> {
    SURFACES.iter().find(|surface| surface.id == id)
}

/// Every catalog ID, in catalog order.
pub(crate) fn ids() -> impl Iterator<Item = &'static str> {
    SURFACES.iter().map(|surface| surface.id)
}

pub(crate) fn tool_approval_hosts() -> impl Iterator<Item = &'static str> {
    SURFACES
        .iter()
        .filter(|host| host.support(Feature::ToolApproval).reason().is_none())
        .map(|host| host.id)
}

pub(crate) const OPENCODE_V2_REFUSAL: &str = "Hub writes OpenCode 1.x entries. Configure OpenCode 2.x servers under `mcp.servers` in OpenCode.";

/// Recognize the V2 server map without confusing it with a V1 server named
/// `servers`, whose `type` or `enabled` field has a scalar value.
pub(crate) fn opencode_v2_file(source: &str, format: Format) -> canonic_agent_kit::Result<bool> {
    let (servers, _) = canonic_agent_kit::document::edit(source, format, "mcp", "servers", None)?;
    Ok(servers
        .as_ref()
        .and_then(serde_json::Value::as_object)
        .is_some_and(|map| map.values().all(serde_json::Value::is_object)))
}

#[cfg(test)]
mod tests;
