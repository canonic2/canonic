//! Which Hub tools ask before they run: built in, with `approvals` in
//! `.hub/config.yml` read once when the server starts.
//!
//! Tools that review their own change (a cleanup's inventory, a workflow's
//! program) ask with that review, and `allow` skips it. `setup` always asks.
//! Other tools run without asking unless the configuration sets them to ask;
//! MCP Kit asks for those before Hub runs them.

use crate::integrations::agent_config;
use crate::interface::cli::Cli;
use canonic_mcp_kit::{Approval, Catalog, ToolApproval};
use std::collections::BTreeMap;

/// The approval each tool has before configuration applies.
pub(super) fn built_in(name: &str) -> ToolApproval {
    match name {
        "setup" => ToolApproval::Required,
        "workspace_remove"
        | "workspace_data_reset"
        | "process_forget"
        | "plugin_workflow_run"
        | "plugin_workflow_resume"
        | "mcp_catalog_probe" => ToolApproval::Review,
        _ => ToolApproval::Allow,
    }
}

/// The catalog with the project's configured approvals applied.
///
/// A configuration Hub cannot read leaves the built-in approvals, so Hub stays
/// available to repair it; one that names a tool Hub lacks, or turns off a
/// question that always asks, is refused.
///
/// # Errors
/// Returns the refusal, naming the file.
pub(super) fn apply(catalog: Catalog, cli: &Cli) -> Result<Catalog, String> {
    let Some((file, approvals)) = configured(cli) else {
        return Ok(catalog);
    };
    catalog
        .with_approvals(approvals)
        .map_err(|error| format!("{file}: approvals: {error}"))
}

fn configured(cli: &Cli) -> Option<(String, BTreeMap<String, Approval>)> {
    let root =
        agent_config::commands::root_for(cli, crate::integrations::agent_setup::Scope::Project)
            .ok()?;
    let file = root.path.join(root.config());
    let bytes = std::fs::read(&file).ok()?;
    let name = file.to_string_lossy().into_owned();
    match agent_config::model::shared_config(&bytes, &name) {
        Ok(config) => Some((name, config.approvals)),
        Err(error) => {
            eprintln!("hub mcp serve: built-in tool approvals apply; {error}");
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reviews_can_be_turned_off_but_setup_always_asks() {
        let catalog = super::super::catalog::catalog().unwrap();
        assert!(catalog.asks("workspace_remove"));
        assert!(!catalog.driver_asks("workspace_remove"));
        assert!(!catalog.asks("process_list"));
        let configured = catalog
            .clone()
            .with_approvals([
                ("workspace_remove", Approval::Allow),
                ("process_list", Approval::Ask),
            ])
            .unwrap();
        assert!(!configured.asks("workspace_remove"));
        assert!(configured.driver_asks("process_list"));
        assert!(
            catalog
                .clone()
                .with_approvals([("setup", Approval::Allow)])
                .is_err()
        );
        assert!(
            catalog
                .with_approvals([("acme_tool", Approval::Ask)])
                .is_err()
        );
    }
}
