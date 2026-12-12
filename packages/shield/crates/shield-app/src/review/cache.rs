//! The per-user cache folder and the coverage facts status compares agents'
//! files with. Compiled plans themselves belong to `files.rs`.
use super::Error;
use crate::{configuration::Evaluator, policy};
use std::path::PathBuf;

/// Nonauthorizing coverage facts of the policy files' plan: Codex prefix
/// rules and MCP connections the agents' files should match.
pub(in crate::review) struct Inspection {
    prefixes: Vec<policy::rules::agent_outputs::CodexPrefix>,
    connections: crate::mcp_connections::Connections,
    automatic_mcp: bool,
    explicit: bool,
}

impl Inspection {
    /// The coverage facts of `evaluator`, the plan the policy files load.
    pub(in crate::review) fn of(evaluator: &Evaluator) -> Self {
        Self {
            prefixes: evaluator.codex_prefixes().to_vec(),
            connections: evaluator.effective().mcp_connections().clone(),
            automatic_mcp: evaluator.has_mcp_integrations(),
            explicit: evaluator.effective().explicit_access(),
        }
    }
    /// Whether the policy is explicit, where prefix publication needs review.
    pub(in crate::review) fn explicit(&self) -> bool {
        self.explicit
    }
    pub(in crate::review) fn codex_prefixes(&self) -> &[policy::rules::agent_outputs::CodexPrefix] {
        &self.prefixes
    }
    pub(in crate::review) fn mcp_connections(&self) -> &crate::mcp_connections::Connections {
        &self.connections
    }
    pub(in crate::review) fn mcp_connection(
        &self,
        agent: &str,
        alias: &str,
    ) -> Option<&crate::mcp_connections::Connection> {
        self.connections.values().find(|connection| {
            connection.enabled
                && connection
                    .agents
                    .get(agent)
                    .is_some_and(|name| name == alias)
        })
    }
    pub(in crate::review) fn has_mcp_integrations(&self) -> bool {
        self.automatic_mcp
    }
}

/// The per-user cache folder: compiled plans and pack artifacts.
pub(super) fn default_directory() -> Result<PathBuf, Error> {
    default_location().map(|(directory, _)| directory)
}

/// Prepare the platform directories above Shield's pack store on first write.
/// The platform's home or configured cache base must already exist.
pub(super) fn prepare_pack_store() -> Result<PathBuf, Error> {
    let (directory, base) = default_location()?;
    if !base.is_dir() {
        return Err(std::io::Error::from(std::io::ErrorKind::NotFound).into());
    }
    if let Some(parent) = directory
        .parent()
        .filter(|parent| *parent != base.as_path())
    {
        let mut builder = std::fs::DirBuilder::new();
        builder.recursive(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        builder.create(parent)?;
    }
    Ok(directory.join("packs"))
}

/// The cache directory and the existing user directory it is based on.
fn default_location() -> Result<(PathBuf, PathBuf), Error> {
    #[cfg(test)]
    {
        static CLEARED: std::sync::Once = std::sync::Once::new();
        let base = std::env::temp_dir().canonicalize()?;
        let directory = base.join(format!("shield-unit-cache-{}", std::process::id()));
        // Process IDs are reused: an earlier test process can have left plans here.
        CLEARED.call_once(|| {
            let _ = std::fs::remove_dir_all(&directory);
        });
        Ok((directory, base))
    }
    #[cfg(not(test))]
    {
        #[cfg(target_os = "windows")]
        return std::env::var_os("LOCALAPPDATA")
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
            .map(|base| (base.join("Shield/Cache"), base))
            .ok_or(Error::Invalid("Local AppData unavailable; use --cache-dir"));
        #[cfg(not(target_os = "windows"))]
        {
            let home = std::env::var_os("HOME")
                .map(PathBuf::from)
                .filter(|p| p.is_absolute())
                .ok_or(Error::Invalid(
                    "home directory unavailable; use --cache-dir",
                ))?;
            #[cfg(target_os = "macos")]
            return Ok((home.join("Library/Caches/Shield"), home));
            #[cfg(not(target_os = "macos"))]
            return Ok(std::env::var_os("XDG_CACHE_HOME")
                .map(PathBuf::from)
                .filter(|p| p.is_absolute())
                .map_or_else(
                    || (home.join(".cache/shield"), home),
                    |base| (base.join("shield"), base),
                ));
        }
    }
}
