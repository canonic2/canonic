//! Owned MCP host registration for `hub mcp setup`, on `canonic-agent-kit`.
pub(crate) mod detection;
mod workflow;

use clap::Args;
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

pub use crate::integrations::agent_setup::workflow::{human, run};
pub use canonic_agent_kit::{
    Context, Error, Result, Scope, Tool, default_agent_homes as agent_homes, document,
    native_state, storage,
};

/// Common options for terminal or unattended setup.
#[derive(Args, Clone, Debug, Default)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "Each boolean is one independent CLI option"
)]
pub struct Options {
    /// Agent to install or repair; repeat for multiple agents. Omit for a picker.
    #[arg(long = "agent")]
    pub agents: Vec<String>,
    /// Configure this project, or explicitly configure this OS user's agents.
    #[arg(long, value_enum, default_value = "project")]
    pub scope: Scope,
    /// Remove only the selected owned registrations.
    #[arg(long)]
    pub remove: bool,
    /// Start from current tool permission defaults instead of the saved selection.
    #[arg(long, conflicts_with = "remove")]
    pub reset_tool_permissions: bool,
    /// Open the tool permissions picker before applying setup.
    #[arg(long, conflicts_with_all = ["remove", "approved"])]
    pub tool_permissions: bool,
    /// Inspect the selected changes without writes or confirmation (also with --json).
    #[arg(long)]
    pub dry_run: bool,
    /// Apply the selected changes without a terminal confirmation; requires --agent.
    #[arg(long, conflicts_with = "dry_run", requires = "agents")]
    pub yes: bool,
    /// Show the full registration inventory.
    #[arg(long)]
    pub details: bool,
    /// Approve only these tools; repeat for several, omit NAME for none. Omit the option to preserve saved choices or host policy.
    #[arg(long = "approve-tool", conflicts_with = "remove", num_args = 0..=1, action = clap::ArgAction::Append)]
    pub approved: Option<Vec<String>>,
}

impl Options {
    #[cfg(test)]
    pub(crate) fn to_kit(&self) -> canonic_agent_kit::Options {
        self.clone().into_kit()
    }

    /// Agent Kit's options; `details` and the `--approve-tool` parser stay Hub's.
    pub(crate) fn into_kit(self) -> canonic_agent_kit::Options {
        canonic_agent_kit::Options {
            agents: self.agents,
            scope: self.scope,
            remove: self.remove,
            reset_tool_permissions: self.reset_tool_permissions,
            tool_permissions: self.tool_permissions,
            dry_run: self.dry_run,
            yes: self.yes,
            approved: self.approved,
        }
    }
}

/// Resolve native user configuration, the installed executable and Hub's project root.
pub(crate) fn context(root: &Path, explicit: bool, arguments: Vec<String>) -> Result<Context> {
    let resolved = if explicit {
        root.canonicalize()?
    } else {
        project_root(root)?
    };
    Context::local_at_root("hub", &resolved, arguments)
}

/// Codex's user folder: `CODEX_HOME` from `agent_homes`, otherwise `.codex`
/// in `home`.
pub(crate) fn codex_home(agent_homes: &BTreeMap<String, PathBuf>, home: &Path) -> PathBuf {
    agent_homes
        .get("codex")
        .cloned()
        .unwrap_or_else(|| home.join(".codex"))
}

/// Find the closest checkout boundary without invoking Git.
pub fn project_root(start: &Path) -> Result<PathBuf> {
    let start = start.canonicalize()?;
    for directory in start.ancestors() {
        if directory.join(".git").exists()
            || crate::features::configuration::location::present(directory)
        {
            return Ok(directory.to_path_buf());
        }
    }
    Ok(start)
}

#[cfg(test)]
mod tests;
