//! Select tool permissions from explicit choices, prior registrations and catalog defaults.
use super::{
    PreparationSession,
    claude::{offered_tools, records_permission_selection, setting_rules},
    ownership::{saved_entry, saved_record},
};
use crate::{Context, Options, SetupPolicy, agents, inputs::Inputs};
use std::collections::BTreeMap;

impl PreparationSession<'_> {
    /// Return the initial tool-permission picker marks and whether they came from a saved choice.
    #[must_use]
    pub fn picker_defaults(&self, options: &Options) -> (Vec<String>, bool) {
        let selection = approved(
            self.context,
            options,
            &options.agents,
            &self.inputs,
            self.policy,
            true,
        );
        (selection.approved, selection.saved)
    }
}

/// The approvals each selected approval agent writes, and the absent tools it
/// keeps unapproved. Removal writes no approvals; remembered tools are read
/// even for an empty catalog, which still records them.
pub(super) fn select_approvals(
    context: &Context,
    options: &Options,
    inputs: &Inputs,
    policy: SetupPolicy,
) -> (BTreeMap<String, Vec<String>>, BTreeMap<String, Vec<String>>) {
    let mut approvals = BTreeMap::new();
    let mut remembered = BTreeMap::new();
    for agent in agents::APPROVALS
        .iter()
        .filter_map(|id| options.agents.iter().find(|agent| agent.as_str() == *id))
    {
        let selection = approved(
            context,
            options,
            std::slice::from_ref(agent),
            inputs,
            policy,
            false,
        );
        if !context.tools.is_empty() && selection.active && !options.remove {
            approvals.insert(agent.clone(), selection.approved);
        }
        remembered.insert(agent.clone(), selection.remembered);
    }
    (approvals, remembered)
}

/// Return approved tool names in catalog order and whether an explicit or saved
/// selection was found, including an empty selection. Explicit choices win;
/// otherwise reuse saved approvals unless resetting, then use catalog defaults.
/// A saved selection keeps the tools it left unapproved; tools it never offered
/// take their catalog default unless `policy.omit_default_approvals` is set.
fn approved(
    context: &Context,
    options: &Options,
    selected_agents: &[String],
    inputs: &Inputs,
    policy: SetupPolicy,
    for_picker: bool,
) -> Approvals {
    let saved = (!options.reset_tool_permissions)
        .then(|| {
            current_approvals(
                context,
                options,
                selected_agents,
                inputs,
                policy.project_ledger_dir,
            )
        })
        .flatten();
    let active = !policy.omit_default_approvals
        || options.approved.is_some()
        || options.reset_tool_permissions
        || saved.is_some();
    // Catalog order, so the review reads the same however the set was found.
    let approved = context
        .tools
        .iter()
        .filter(|tool| match (&options.approved, &saved) {
            (Some(explicit), _) => explicit.contains(&tool.name),
            (None, Some(saved)) => {
                saved.approved.contains(&tool.name)
                    || (!policy.omit_default_approvals
                        && tool.approved
                        && saved
                            .offered
                            .as_ref()
                            .is_some_and(|offered| !offered.contains(&tool.name)))
            }
            (None, None) => (for_picker || active) && tool.approved,
        })
        .map(|t| t.name.clone())
        .collect();
    // Unapproved tools a saved selection offered that left the catalog. Each
    // format records them as offered and never approved, so a tool that
    // returns in a later release keeps the user's unapproval instead of
    // looking new and taking its default. Only a reset forgets them; the
    // picker shows only the current catalog, so choosing there keeps them.
    let remembered = saved
        .as_ref()
        .and_then(|saved| saved.offered.as_ref().map(|offered| (saved, offered)))
        .map_or_else(Vec::new, |(saved, offered)| {
            let mut remembered: Vec<String> = Vec::new();
            for name in offered {
                if !saved.approved.contains(name)
                    && !context.tools.iter().any(|tool| tool.name == *name)
                    && !remembered.contains(name)
                {
                    remembered.push(name.clone());
                }
            }
            remembered
        });
    Approvals {
        approved,
        remembered,
        saved: options.approved.is_some() || saved.is_some(),
        active,
    }
}

/// The tools a setup approves, the absent tools it keeps unapproved, and
/// whether an explicit or saved selection was found.
struct Approvals {
    approved: Vec<String>,
    remembered: Vec<String>,
    saved: bool,
    active: bool,
}

/// A selection an earlier setup saved: the tools it approved and, when it
/// recorded them, every tool it offered. Selections saved before setup recorded
/// its offered tools have none, so every unapproved tool stays unapproved.
struct Saved {
    approved: Vec<String>,
    offered: Option<Vec<String>>,
}

/// Approvals an earlier setup left in a publisher definition, Codex entry or Claude settings.
fn current_approvals(
    context: &Context,
    options: &Options,
    selected_agents: &[String],
    inputs: &Inputs,
    project_ledger_dir: Option<&str>,
) -> Option<Saved> {
    if let Some(host) = selected_agents.iter().find_map(|a| agents::config_host(a))
        && let Ok(path) = agents::definition_path(host, context, options.scope, options.remove)
        && let Some(source) = saved_entry(context, &path, inputs, project_ledger_dir)
        && let Some(source) = source.as_str()
    {
        let (approved, offered) = agents::definition_approvals(source);
        return Some(Saved { approved, offered });
    }
    if selected_agents.iter().any(|a| a == "codex")
        && let Ok(destination) = agents::destination(context, "codex", options.scope)
        && let Some(entry) = saved_entry(context, &destination.path, inputs, project_ledger_dir)
        && let Some(tools) = entry["tools"].as_object()
    {
        // The owned entry names every offered tool, approved or prompting.
        return Some(Saved {
            approved: tools
                .iter()
                .filter(|(_, t)| t["approval_mode"] == "approve")
                .map(|(name, _)| name.clone())
                .collect(),
            offered: Some(tools.keys().cloned().collect()),
        });
    }
    if selected_agents.iter().any(|a| a == "claude") {
        let path = agents::claude_settings(context, options.scope);
        let record = saved_record(context, &path, inputs, project_ledger_dir)?;
        if record
            .desired
            .as_ref()
            .is_some_and(|value| value.is_object() && !records_permission_selection(value))
        {
            return None;
        }
        // Read the stable settings so a user can revoke a rule. Recover a
        // missing file or an approved pending write from the recorded value.
        let rules = if !record.pending && inputs.exists(&path).ok()? {
            inputs
                .document(&path, agents::Format::Json)
                .ok()?
                .allowed()
                .ok()?
        } else {
            setting_rules(record.desired.as_ref())
        };
        let offered = offered_tools(record.desired.as_ref());
        // Offered tools too, so one approved before it left the catalog is not
        // remembered as unapproved.
        return Some(Saved {
            approved: context
                .tools
                .iter()
                .map(|t| &t.name)
                .chain(offered.iter().flatten())
                .filter(|name| rules.contains(&agents::claude_rule(&context.product, name)))
                .cloned()
                .collect(),
            offered,
        });
    }
    None
}
