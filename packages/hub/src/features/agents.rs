//! The agents working in a workspace: capability adapters, durable records and
//! requests. Agent records reference Hub workspaces; they never own their lifecycle.

pub(crate) mod api;
pub(crate) mod capabilities;
pub(crate) mod claude;
mod codex;
mod generic;
pub(crate) mod messages;
pub(crate) mod model;
pub(crate) mod observation;
pub(crate) mod operations;
pub(crate) mod outbox;
pub(crate) mod presentation;
pub(crate) mod protocol;
pub(crate) mod read;
pub(crate) mod state;

pub(crate) mod coordination;
#[cfg(test)]
mod tests;

use crate::workspaces::{Error, Result};

/// Vendor syntax, capabilities and host connection for one kind of agent.
pub(crate) trait AgentAdapter: Sync {
    fn id(&self) -> &'static str;
    fn capabilities(&self, connected: bool) -> model::Capabilities;
    fn connect(&self, _host: &str) -> Result<Box<dyn protocol::Backend>> {
        Err(Error::new(
            "agent_capability",
            "this adapter connects to no host; use its terminal launch command",
        ))
    }
    /// Exact MCP client names this adapter recognizes; no executable discovery.
    fn client_names(&self) -> &'static [&'static str];
    fn workspace_handoff_instructions(&self, selection: ProjectSelection) -> String;
}

/// How a handoff command selects its project.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ProjectSelection {
    /// The server found the project from the agent's working directory, so a
    /// terminal there or in one of the project's checkouts selects it too.
    Discovered,
    /// The server was given its project, or found none.
    Explicit,
}

impl ProjectSelection {
    pub(crate) fn of(cli: &crate::interface::cli::Cli) -> Self {
        if !cli.root_explicit && crate::workspaces::project::locate(&cli.root, false).is_ok() {
            Self::Discovered
        } else {
            Self::Explicit
        }
    }

    /// The `hub` invocation that precedes a handoff's subcommand.
    fn command(self) -> &'static str {
        match self {
            Self::Discovered => "hub",
            Self::Explicit => "hub --project ROOT",
        }
    }

    /// When the user's terminal needs a different project selection.
    fn condition(self) -> &'static str {
        match self {
            Self::Discovered => {
                "add --project ROOT only when the user will run it outside this project and its checkouts"
            }
            Self::Explicit => {
                "omitting --project only when the user's terminal is known to select that project"
            }
        }
    }
}

static ADAPTERS: &[&dyn AgentAdapter] = &[&codex::Codex, &claude::Claude];

/// The adapter serving `kind`: Codex, Claude Code, or the generic adapter for
/// another CLI agent of Hub's host catalog.
pub(crate) fn adapter(kind: &str) -> Result<&'static dyn AgentAdapter> {
    if let Some(adapter) = ADAPTERS
        .iter()
        .copied()
        .find(|adapter| adapter.id() == kind)
    {
        return Ok(adapter);
    }
    if crate::integrations::hosts::get(kind).is_some() {
        return Ok(&generic::Generic);
    }
    let mut error = Error::new(
        "agent_capability",
        format!("unknown agent kind {kind}; name codex, claude or another agent ID Hub supports"),
    );
    error.context.insert("kind".into(), kind.into());
    Err(error)
}

/// Client identity is self-reported and selects presentation, never authority.
pub(crate) fn resolve(client_name: &str) -> &'static dyn AgentAdapter {
    ADAPTERS
        .iter()
        .copied()
        .find(|adapter| adapter.client_names().contains(&client_name))
        .unwrap_or(&generic::Generic)
}
