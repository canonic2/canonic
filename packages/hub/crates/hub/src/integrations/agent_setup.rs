//! Owned MCP host registration for `hub mcp setup`, independent of the runtime.
pub(crate) mod agents;
pub(crate) mod detection;
pub(crate) mod document;
pub(crate) mod storage;
mod workflow;

use clap::{Args, ValueEnum};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

pub use crate::integrations::agent_setup::workflow::{human, run};

/// Host configuration destination; project is always the default.
#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, ValueEnum, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Scope {
    #[default]
    Project,
    User,
}

impl From<Scope> for super::hosts::Scope {
    fn from(scope: Scope) -> Self {
        match scope {
            Scope::Project => Self::Project,
            Scope::User => Self::User,
        }
    }
}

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

/// One MCP tool in the explicit approval-maintenance catalog.
#[derive(Clone, Debug)]
pub struct Tool {
    pub name: String,
    pub description: String,
    /// Whether an explicit reset selects approval without asking.
    pub approved: bool,
}

impl Tool {
    pub fn new(name: impl Into<String>, description: impl Into<String>, approved: bool) -> Self {
        Self {
            name: name.into(),
            description: description.into(),
            approved,
        }
    }
}

/// Product-owned launch context, with explicit roots for isolated tests.
#[derive(Clone, Debug)]
pub struct Context {
    pub product: String,
    pub program: PathBuf,
    pub arguments: Vec<String>,
    pub root: PathBuf,
    pub home: PathBuf,
    pub state: PathBuf,
    /// Explicit agent-home overrides captured at the process boundary.
    pub agent_homes: BTreeMap<String, PathBuf>,
    /// The product's catalog for explicit approval maintenance and validation.
    pub tools: Vec<Tool>,
}

impl Context {
    /// Resolve native user configuration and the installed executable.
    pub fn local(product: &str, root: &Path, arguments: Vec<String>) -> Result<Self> {
        Self::local_resolved(product, project_root(root)?, arguments)
    }

    /// Use an explicitly selected root without discovering a containing project.
    pub fn local_at_root(product: &str, root: &Path, arguments: Vec<String>) -> Result<Self> {
        Self::local_resolved(product, root.canonicalize()?, arguments)
    }

    fn local_resolved(product: &str, root: PathBuf, arguments: Vec<String>) -> Result<Self> {
        let (home, state) = native_state()?;
        Ok(Self {
            product: product.into(),
            program: std::env::current_exe()?,
            arguments,
            root,
            home,
            state,
            agent_homes: agent_homes(),
            tools: Vec::new(),
        })
    }

    /// Supply the catalog for explicit approval maintenance.
    #[must_use]
    pub fn with_tools(mut self, tools: Vec<Tool>) -> Self {
        self.tools = tools;
        self
    }
}

/// Agent home and XDG overrides from this process's environment, which move
/// agents' user configuration files.
pub(crate) fn agent_homes() -> BTreeMap<String, PathBuf> {
    [
        ("claude", "CLAUDE_CONFIG_DIR"),
        ("codex", "CODEX_HOME"),
        ("kimi", "KIMI_CODE_HOME"),
        ("copilot-cli", "COPILOT_HOME"),
        ("cline-cli", "CLINE_MCP_SETTINGS_PATH"),
        ("cline-data", "CLINE_DATA_DIR"),
        ("cline-dir", "CLINE_DIR"),
        ("gemini", "GEMINI_CLI_HOME"),
        ("xdg", "XDG_CONFIG_HOME"),
        ("roaming", "APPDATA"),
    ]
    .into_iter()
    .filter_map(|(agent, key)| {
        std::env::var_os(key).map(|value| (agent.into(), PathBuf::from(value)))
    })
    .collect()
}

/// Codex's user folder: `CODEX_HOME` from `agent_homes`, otherwise `.codex`
/// in `home`.
pub(crate) fn codex_home(agent_homes: &BTreeMap<String, PathBuf>, home: &Path) -> PathBuf {
    agent_homes
        .get("codex")
        .cloned()
        .unwrap_or_else(|| home.join(".codex"))
}

/// The canonical home folder and the per-user folder holding setup ledgers and
/// the destination locks every Hub writer of native agent files shares.
pub(crate) fn native_state() -> Result<(PathBuf, PathBuf)> {
    let native_home =
        dirs::home_dir().ok_or_else(|| Error::invalid("Home directory is unavailable"))?;
    let home = native_home.canonicalize()?;
    let native_config = dirs::config_dir()
        .ok_or_else(|| Error::invalid("User configuration directory is unavailable"))?;
    // Resolve an OS alias such as /var before validating owned descendants;
    // linked agent files and directories are still refused by storage.
    let config = native_config
        .strip_prefix(&native_home)
        .map_or_else(|_| native_config.clone(), |suffix| home.join(suffix));
    Ok((home, config.join("Canonic/agent-setup")))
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

pub use canonic_agent_kit::{Error, Result};

#[cfg(test)]
mod tests;
