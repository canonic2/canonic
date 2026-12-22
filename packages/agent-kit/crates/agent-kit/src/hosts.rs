//! One catalog of agent host surfaces: their native configuration files,
//! MCP entry encodings and capability evidence. Own-server setup, third-party
//! publication and setup detection all read this catalog; it is compiled into
//! the binary and never changes from network or documentation refreshes.

mod entries;

use serde::Serialize;

pub use self::entries::{EntryError, NativeConnection, NativeEnv, NativeOAuth, entry};
pub use crate::agents::HOSTS as SURFACES;

/// Additional guidance shown when reviewing a project entry.
#[must_use]
pub fn project_note(id: &str) -> Option<&'static str> {
    get(id)?.project_note
}

/// The catalog revision bound into candidates and receipts. Change it whenever
/// a destination, encoding or capability claim changes.
pub const REVISION: &str = "2026-12-11.1";

pub use crate::{Format, Scope, SurfaceFile as File};

/// A capability a caller may rely on when projecting a source into a host.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Feature {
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
    /// Write per-tool approvals the host enforces.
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
pub enum Evidence {
    /// A dated primary vendor source describes the capability.
    VendorDocumented {
        source: &'static str,
        retrieved: &'static str,
    },
    /// The adapter projects this capability for the host.
    AdapterImplemented,
    /// A named deterministic test exercises the projection.
    FixtureCovered { test: &'static str },
}

/// Whether a caller may rely on a feature for a host, and why.
#[derive(Clone, Copy, Debug, Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum Support {
    Supported { evidence: &'static [Evidence] },
    Unavailable { reason: &'static str },
    Unknown { reason: &'static str },
}

impl Support {
    /// The reason a feature cannot be used, for refusals and pickers.
    #[must_use]
    pub fn reason(&self) -> Option<&'static str> {
        match self {
            Self::Supported { .. } => None,
            Self::Unavailable { reason } | Self::Unknown { reason } => Some(reason),
        }
    }
}

/// A native surface and the evidence for its supported capabilities.
pub struct Surface {
    pub(crate) registration: &'static crate::Surface,
    pub(crate) capabilities: &'static [(Feature, Support)],
    pub(crate) schema: crate::entries::Schema,
    pub(crate) tool_rules: Option<crate::permissions::RuleWriter>,
    pub(crate) home: crate::agents::Home,
    pub(crate) alternate: crate::agents::Alternate,
    pub(crate) project_note: Option<&'static str>,
    #[cfg(feature = "terminal")]
    pub(crate) launch: Option<crate::terminal::Launch>,
}

impl std::ops::Deref for Surface {
    type Target = crate::Surface;

    fn deref(&self) -> &Self::Target {
        self.registration
    }
}

const NO_EVIDENCE: Support = Support::Unknown {
    reason: "no reviewed evidence for this host",
};

impl Surface {
    /// The recorded support for `feature`; absent claims are unknown.
    #[must_use]
    pub fn support(&self, feature: Feature) -> Support {
        self.capabilities
            .iter()
            .find(|(candidate, _)| *candidate == feature)
            .map_or(NO_EVIDENCE, |(_, support)| *support)
    }

    /// The registration file for `scope`, or why it is unavailable.
    ///
    /// # Errors
    /// Returns the reason the host cannot register a server in this scope.
    pub fn file(&self, scope: Scope) -> Result<File, &'static str> {
        self.registration.file(scope)
    }

    #[must_use]
    pub fn version_requirement(&self, scope: Scope) -> Option<&'static str> {
        self.registration.version_requirement_for(scope)
    }

    /// Why PATH detection alone cannot select this surface in this scope.
    #[must_use]
    pub fn automatic_refusal(&self, scope: Scope) -> Option<&'static str> {
        self.file(scope)
            .err()
            .or_else(|| self.version_requirement(scope))
    }
}

/// The surface with this exact ID.
#[must_use]
pub fn get(id: &str) -> Option<&'static Surface> {
    SURFACES.iter().find(|surface| surface.id == id)
}

/// Every catalog ID, in catalog order.
pub fn ids() -> impl Iterator<Item = &'static str> {
    SURFACES.iter().map(|surface| surface.id)
}

pub const OPENCODE_V2_REFUSAL: &str = "This adapter writes OpenCode 1.x entries. Configure OpenCode 2.x servers under `mcp.servers` in OpenCode.";

/// Recognize the V2 server map without confusing it with a V1 server named
/// `servers`, whose `type` or `enabled` field has a scalar value.
///
/// # Errors
/// Returns an error when the document cannot be decoded in the selected format.
pub fn opencode_v2_file(source: &str, format: Format) -> crate::Result<bool> {
    crate::entries::opencode_v2_file(source, format)
}

#[cfg(test)]
mod tests;
