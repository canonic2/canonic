//! Registration and discovery share one ordered list of host adapters.
use super::{Context, Error, Result, Scope};

pub(crate) mod agy;
mod amp;
mod augment;
mod augment_cli;
pub(crate) mod claude;
mod cline;
mod cline_cli;
pub(crate) mod codex;
pub(crate) mod copilot_cli;
mod copilot_vscode;
mod cursor;
mod droid;
mod evidence;
pub(crate) mod gemini;
mod goose;
mod kilo;
mod kimi;
mod kiro;
mod manager;
pub(crate) mod opencode;
mod paths;
mod qwen;
mod windsurf;

pub use claude::claude_rule;
pub(crate) use claude::claude_settings;
pub(crate) use codex::codex_approvals;
pub use manager::{CONFIG_HOSTS, ConfigHost, HUB, config_host};
pub(crate) use manager::{
    definition, definition_approvals, definition_in_current_form, definition_path,
    definition_unapproved, prompt_handlers,
};
pub use paths::destination_file;
pub(crate) use paths::{
    Alternate, Destination, Home, destination, project_directory, supports_project_directory,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Format {
    Json,
    Jsonc,
    Toml,
    Yaml,
}

/// One native MCP configuration file location, root collection key and format.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
pub struct SurfaceFile {
    /// Path relative to the project root or user home before host overrides.
    pub path: &'static str,
    /// Root collection key holding named server entries (literal key, e.g. `amp.mcpServers`).
    pub key: &'static str,
    /// Document format for this file.
    pub format: Format,
}

/// Scope-specific version caveat that keeps automatic discovery from selecting a host implicitly.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VersionRequirement {
    /// Scope where the caveat applies; `None` means both project and user scopes.
    pub scope: Option<Scope>,
    /// Human-readable explanation of the version constraint.
    pub reason: &'static str,
}

/// One coding-agent surface in Canonic's shared catalog.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Surface {
    /// Canonical lowercase identifier (`claude`, `codex`, `agy`, `copilot-cli`, ...).
    pub id: &'static str,
    /// Human-readable display label (`Claude Code`, `Antigravity CLI`, ...).
    pub name: &'static str,
    /// Unambiguous CLI executable names on `PATH` for discovery.
    pub executables: &'static [&'static str],
    /// Project-scope MCP configuration file, or the refusal reason when unavailable.
    pub project: std::result::Result<SurfaceFile, &'static str>,
    /// User-scope MCP configuration file, or the refusal reason when unavailable.
    pub user: std::result::Result<SurfaceFile, &'static str>,
    /// Other surface IDs sharing the same project-scope MCP file.
    pub shares_project_file_with: &'static [&'static str],
    /// Version requirement preventing automatic selection when present for the active scope.
    pub version_requirement: Option<VersionRequirement>,
}

impl Surface {
    /// Native MCP configuration file for `scope`, or the refusal reason when unavailable.
    ///
    /// # Errors
    /// Returns the static unavailability reason when automatic registration is unsupported in `scope`.
    pub const fn file(&self, scope: Scope) -> std::result::Result<SurfaceFile, &'static str> {
        match scope {
            Scope::Project => self.project,
            Scope::User => self.user,
        }
    }

    /// Version caveat active for `scope`, if any.
    #[must_use]
    pub const fn version_requirement_for(&self, scope: Scope) -> Option<&'static str> {
        match self.version_requirement {
            Some(VersionRequirement {
                scope: None,
                reason,
            }) => Some(reason),
            Some(VersionRequirement {
                scope: Some(Scope::Project),
                reason,
            }) if matches!(scope, Scope::Project) => Some(reason),
            Some(VersionRequirement {
                scope: Some(Scope::User),
                reason,
            }) if matches!(scope, Scope::User) => Some(reason),
            _ => None,
        }
    }

    /// Whether `PATH` discovery may preselect this surface automatically in `scope`.
    #[must_use]
    pub const fn auto_discoverable(&self, scope: Scope) -> bool {
        !self.executables.is_empty()
            && self.file(scope).is_ok()
            && self.version_requirement_for(scope).is_none()
    }
}

const fn json_file(path: &'static str, key: &'static str) -> SurfaceFile {
    SurfaceFile {
        path,
        key,
        format: Format::Json,
    }
}

const MCP_SERVERS: &str = "mcpServers";

// Preserve both public slices, including their types and iteration order.
macro_rules! catalog {
    ($($agent:ident),+ $(,)?) => {
        /// Every known coding-agent surface in canonical order.
        pub const SURFACES: &[Surface] = &[$($agent::SURFACE),+];
        /// Every known coding-agent surface with its capability evidence.
        pub const HOSTS: &[crate::hosts::Surface] = &[$($agent::HOST),+];
    };
}

catalog!(
    claude,
    codex,
    copilot_vscode,
    copilot_cli,
    cursor,
    gemini,
    agy,
    kilo,
    kiro,
    kimi,
    opencode,
    qwen,
    amp,
    droid,
    windsurf,
    cline,
    cline_cli,
    augment,
    augment_cli,
    goose,
);

/// Every known coding-agent surface in canonical order.
#[must_use]
pub const fn surfaces() -> &'static [Surface] {
    SURFACES
}

/// Look up one coding-agent surface by its canonical identifier.
#[must_use]
pub fn surface(id: &str) -> Option<&'static Surface> {
    SURFACES.iter().find(|candidate| candidate.id == id)
}

/// Ordered setup identifiers and their unambiguous CLI discovery names:
/// configuration hosts first, then each coding-agent surface.
pub fn catalog() -> impl Iterator<Item = (&'static str, &'static [&'static str])> {
    CONFIG_HOSTS
        .iter()
        .map(|host| (host.id, &[][..]))
        .chain(SURFACES.iter().map(|s| (s.id, s.executables)))
}

pub(crate) fn launch_command(context: &Context, scope: Scope) -> Result<&str> {
    if let Some(command) = &context.launch_command {
        return Ok(command);
    }
    if scope == Scope::Project {
        return Ok(&context.product);
    }
    context
        .program
        .to_str()
        .ok_or_else(|| Error::invalid("Executable path is not Unicode"))
}

/// Agents whose tool approvals setup writes: Codex in its server entry, Claude
/// Code as `permissions.allow` rules in a separate settings file, and Hub in
/// the definition it publishes.
pub(crate) const APPROVALS: &[&str] = &[HUB.id, claude::SURFACE.id, codex::SURFACE.id];
