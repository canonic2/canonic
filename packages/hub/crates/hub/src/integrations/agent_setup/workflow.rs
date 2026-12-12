//! Hub's policy, brief summaries and confirmation wrapper over `canonic-agent-kit`.
use super::{Context, Error, Options, Result, Scope};
use canonic_agent_kit::{Authorization, PreparationSession, SetupPolicy};
use serde_json::{Value, json};
use std::{
    io::{self, IsTerminal, Write},
    path::PathBuf,
};

/// Hub's shared registration policy: omit default approvals on fresh setup,
/// store project-scope ledgers in `.hub/local/agent-setup`, and trace preflight spawns.
pub(super) const POLICY: SetupPolicy = SetupPolicy {
    authorization: Authorization::ConfirmOrExplicitYes,
    project_directory: false,
    exclusive_routes: false,
    omit_default_approvals: true,
    project_ledger_dir: Some(".hub/local/agent-setup"),
    catalog_observer: Some(catalog_trace),
};

fn catalog_trace(program: &std::path::Path) -> Box<dyn std::any::Any> {
    Box::new(crate::interface::trace::spawn(program.as_os_str()))
}

/// A reviewed Hub MCP setup plan backed by `canonic-agent-kit`.
pub(super) struct Plan {
    root: PathBuf,
    scope: Scope,
    remove: bool,
    inner: canonic_agent_kit::Plan,
}

impl Plan {
    #[must_use]
    pub(super) fn review(&self) -> Value {
        self.inner.review()
    }

    pub(super) fn apply(self) -> Result<Value> {
        // Create `.hub/local/` only for a plan whose reviewed inputs still hold.
        self.inner.check_inputs()?;
        if self.inner.uses_project_ledgers() {
            crate::integrations::mcp_project::prepare_local(&self.root)
                .map_err(|error| Error::invalid(error.to_string()))?;
        }
        self.inner.apply()
    }

    fn brief(&self, applied: bool) -> Value {
        let changed = self.inner.has_changes();
        let agents = self.inner.agents();
        let actions = if changed {
            vec![format!(
                "{} Hub's MCP registration",
                if self.remove { "Remove" } else { "Configure" }
            )]
        } else {
            Vec::new()
        };
        json!({
            "root": self.root,
            "scope": self.scope,
            "agents": agents,
            "changed": changed,
            "changes": actions,
            "applied": applied,
            "reload_required": applied && changed,
            "inspection": "hub mcp setup --dry-run --details",
            "version_requirements": self.inner.version_requirements(),
        })
    }
}

fn validate_options(options: &Options) -> Result<()> {
    if options.reset_tool_permissions && options.remove {
        return Err(Error::selection(
            "--reset-tool-permissions conflicts with --remove",
        ));
    }
    if options.tool_permissions && options.remove {
        return Err(Error::selection(
            "--tool-permissions conflicts with --remove",
        ));
    }
    if options.tool_permissions && options.approved.is_some() {
        return Err(Error::selection(
            "--tool-permissions conflicts with --approve-tool",
        ));
    }
    if options.yes && options.agents.is_empty() {
        return Err(Error::selection(
            "--yes requires explicit --agent selections",
        ));
    }
    Ok(())
}

fn validate_product(context: &Context) -> Result<()> {
    if context.product != "hub" {
        return Err(Error::invalid("Unknown setup product"));
    }
    Ok(())
}

/// Prepare every selected host before any writes. This function never prompts.
#[cfg(test)]
pub(super) fn prepare(context: &Context, options: &Options) -> Result<Plan> {
    validate_product(context)?;
    validate_options(options)?;
    let inner = canonic_agent_kit::prepare_with_policy(context, &options.to_kit(), POLICY)?;
    Ok(Plan {
        root: context.root.clone(),
        scope: options.scope,
        remove: options.remove,
        inner,
    })
}

#[cfg(test)]
pub(super) fn picker_defaults(context: &Context, options: &Options) -> (Vec<String>, bool) {
    PreparationSession::new(context, options.scope, POLICY).picker_defaults(&options.to_kit())
}

/// A concise human report over the same metadata exposed to JSON callers.
#[must_use]
pub fn human(value: &Value) -> String {
    if value.get("changes").is_some() {
        let mut summary = crate::integrations::agent_config::summary::human(value);
        for requirement in value["version_requirements"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
        {
            summary.push('\n');
            summary.push_str(requirement);
        }
        return summary;
    }
    canonic_agent_kit::human(value)
}

/// Guided selection or `--yes`, with optional interactive tool-permission review.
pub fn run(context: &Context, options: Options, machine: bool) -> Result<Value> {
    validate_product(context)?;
    validate_options(&options)?;
    let interactive =
        !options.yes && !machine && io::stdin().is_terminal() && io::stdout().is_terminal();
    if options.agents.is_empty() && !interactive {
        return Err(Error::ConfirmationRequired(
            "Pass --agent and --yes for unattended setup, or run hub setup in a terminal".into(),
        ));
    }
    let session = PreparationSession::new(context, options.scope, POLICY);
    let details = options.details;
    let Some(kit_options) = session.select(options.into_kit(), interactive)? else {
        return Ok(json!({"cancelled_by_user": true}));
    };
    let inner = session.prepare(&kit_options)?;
    drop(session);
    let plan = Plan {
        root: context.root.clone(),
        scope: kit_options.scope,
        remove: kit_options.remove,
        inner,
    };
    if kit_options.dry_run {
        return Ok(if details {
            plan.review()
        } else {
            plan.brief(false)
        });
    }
    let changed = plan.inner.has_changes();
    let summary = plan.brief(true);
    let has_approved = plan
        .inner
        .approvals()
        .values()
        .any(|tools| !tools.is_empty());
    if kit_options.yes
        && !kit_options.remove
        && (kit_options
            .approved
            .as_ref()
            .is_some_and(|tools| !tools.is_empty())
            || (has_approved && changed))
    {
        return Err(Error::ConfirmationRequired(
            "Tool approvals need review. Run `hub mcp setup` without --yes in a terminal.".into(),
        ));
    }
    if !kit_options.yes && !interactive && changed {
        return Err(Error::ConfirmationRequired(
            "Run setup with --yes for unattended setup, or use a terminal to choose Apply".into(),
        ));
    }
    if !kit_options.remove && changed {
        plan.inner.preflight(POLICY)?;
    }
    if !kit_options.yes && changed {
        let mut output = io::stdout().lock();
        writeln!(output, "{}", human(&plan.brief(false)))?;
        for (agent, approved) in plan.inner.approvals() {
            if !approved.is_empty() {
                writeln!(
                    output,
                    "  Run without asking ({agent}): {}",
                    approved.join(", ")
                )?;
            }
        }
        drop(output);
        if !canonic_tui_kit::runtime::prompts::setup::confirm(
            "Configure Hub's MCP registration. Use --dry-run --details to inspect configuration.",
        )? {
            return Ok(json!({"cancelled_by_user": true}));
        }
    }
    let result = plan.apply()?;
    Ok(if details { result } else { summary })
}
