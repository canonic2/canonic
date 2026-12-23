//! Reconcile Claude settings shared by permissions, project servers and hooks.
use super::{
    Change, Kind, hooks,
    ownership::{owned_sides, read_ledger},
};
use crate::{Context, Error, Options, Result, Scope, agents, inputs::Inputs, storage};
use serde_json::{Value, json};
use std::collections::BTreeSet;

/// Tools left unapproved by this setup that Claude Code still approves through
/// permission rules setup did not write, such as one the user added or a
/// server-wide `mcp__<product>` rule, and those rules. Setup never removes them.
pub(super) fn claude_other_rules(
    context: &Context,
    options: &Options,
    approved: &[String],
    inputs: &Inputs,
    project_ledger_dir: Option<&str>,
) -> Result<(Vec<String>, Vec<String>)> {
    let path = agents::claude_settings(context, options.scope);
    if !inputs.exists(&path)? {
        return Ok((Vec::new(), Vec::new()));
    }
    let current = inputs.document(&path, agents::Format::Json)?.allowed()?;
    // As in claude_approvals: an interrupted publication may own either side.
    let record = read_ledger(context, &path, inputs, project_ledger_dir)?.record;
    let owned: Vec<String> = owned_sides(record.as_ref())
        .flat_map(|rules| setting_rules(Some(rules)))
        .collect();
    let server = format!("mcp__{}", context.product);
    let others: Vec<String> = current
        .into_iter()
        .filter(|rule| !owned.contains(rule))
        .filter(|rule| {
            *rule == server
                || rule
                    .strip_prefix(&server)
                    .is_some_and(|rest| rest.starts_with("__"))
        })
        .collect();
    let covers = |tool: &str| {
        others.iter().any(|rule| {
            *rule == server
                || *rule == format!("{server}__*")
                || *rule == agents::claude_rule(&context.product, tool)
        })
    };
    let kept = context
        .tools
        .iter()
        .map(|tool| &tool.name)
        .filter(|tool| options.remove || !approved.contains(tool))
        .filter(|tool| covers(tool))
        .cloned()
        .collect();
    Ok((kept, others))
}

/// Claude Code permission rules for the approved tools. Setup owns only the
/// rules it added; a rule the user already had is left alone and never removed.
pub(super) fn claude_approvals(
    context: &Context,
    options: &Options,
    approved: &[String],
    remembered: &[String],
    write_approvals: bool,
    inputs: &Inputs,
    project_ledger_dir: Option<&str>,
) -> Result<Option<Change>> {
    let path = agents::claude_settings(context, options.scope);
    let before = inputs.read(&path)?;
    let ledger = read_ledger(context, &path, inputs, project_ledger_dir)?;
    let record = ledger.record.as_ref();
    let owned = owned_claude_rules(record);
    let desired: Vec<String> = if options.remove {
        Vec::new()
    } else {
        approved
            .iter()
            .map(|tool| agents::claude_rule(&context.product, tool))
            .collect()
    };
    if record.is_none() && (options.remove || (!write_approvals && context.prompt_hook.is_none())) {
        return Ok(None);
    }
    let source = before.as_deref().unwrap_or("{}\n");
    let stale: Vec<String> = owned
        .iter()
        .filter(|rule| !desired.contains(rule))
        .cloned()
        .collect();
    let document = inputs.document(&path, agents::Format::Json)?;
    let (current, rules) = document.plan_allow_list(&stale, &desired)?;
    let hook = hooks::claude(
        &document,
        record,
        context.prompt_hook.as_ref().filter(|_| !options.remove),
    )?;
    let edited = document.edit_settings(
        rules.as_deref().map(|rules| ("allow", rules)),
        hook.groups_for_edit(),
    )?;
    let owned_enabled = owned_sides(record).any(records_enabled_mcpjson_server);
    let enable_server = !desired.is_empty() || hook.owned.is_some();
    let (edited, now_enabled) = apply_claude_mcpjson_approval(
        context,
        options,
        &path,
        before.as_deref(),
        edited,
        owned_enabled,
        record.is_some_and(|r| r.pending),
        enable_server,
    )?;
    let now_owned: Vec<String> = desired
        .iter()
        .filter(|rule| owned.contains(rule) || !current.contains(rule))
        .cloned()
        .collect();
    let after = if before.is_none() && edited == source {
        None
    } else {
        Some(edited)
    };
    // Preserve an empty selection for a known catalog. Settings that only
    // managed a hook leave the first future catalog free to propose defaults.
    let recorded_selection = owned_sides(record).any(records_permission_selection);
    // A selection also records the tools it offered, so a later setup can
    // approve tools added since by default. A selection saved without them
    // keeps its shape until the user chooses approvals again.
    let recorded_offered = record.and_then(|r| offered_tools(r.desired.as_ref()));
    let previous_selection = match (recorded_selection, recorded_offered) {
        (false, _) => Selection::None,
        (true, None) => Selection::Unrecorded,
        (true, Some(offered)) => Selection::Offered(offered),
    };
    let desired = (!options.remove).then(|| {
        let selection = match &previous_selection {
            Selection::None if !write_approvals => Selection::None,
            Selection::Unrecorded if !options.chooses_approvals() => Selection::Unrecorded,
            // Remembered tools left the catalog unapproved and get no rule.
            _ => Selection::Offered(
                context
                    .tools
                    .iter()
                    .map(|t| t.name.clone())
                    .chain(remembered.iter().cloned())
                    .collect(),
            ),
        };
        settings_record(&now_owned, hook.owned, selection, now_enabled)
    });
    let previous =
        record.map(|_| settings_record(&owned, hook.observed, previous_selection, owned_enabled));
    let (record, ownership) = ledger.next_record(context, previous, desired);
    Ok(Some(Change {
        kind: Kind::Approvals,
        agents: vec!["claude".into()],
        record,
        path,
        before,
        after,
        ledger: ledger.path,
        ledger_before: ledger.before,
        legacy_ledger: ledger.legacy,
        ownership,
        launch: None,
    }))
}

/// What a Claude settings record says about tool approvals.
enum Selection {
    /// No saved selection; the record only tracks a hook, if any.
    None,
    /// A selection saved without the tools it offered.
    Unrecorded,
    /// A selection with every tool it offered.
    Offered(Vec<String>),
}

/// The owned Claude settings value for a selection, any hook, and project server approval.
fn settings_record(
    rules: &[String],
    hook: Option<Value>,
    selection: Selection,
    enabled_server: bool,
) -> Value {
    let mut value = match selection {
        Selection::None => json!({}),
        Selection::Unrecorded if hook.is_none() && !enabled_server => return json!(rules),
        Selection::Unrecorded => json!({"permission_rules":rules}),
        Selection::Offered(offered) => json!({"permission_rules":rules,"tools":offered}),
    };
    if let Some(hook) = hook {
        value["prompt_hook"] = hook;
    }
    if enabled_server {
        value["enabled_mcpjson_server"] = json!(true);
    }
    value
}

fn owned_claude_rules(record: Option<&storage::Record>) -> Vec<String> {
    // An interrupted publication may have written either side of the record.
    let mut owned = record.map_or_else(Vec::new, |r| setting_rules(r.desired.as_ref()));
    if let Some(r) = record.filter(|r| r.pending) {
        for rule in setting_rules(r.previous.as_ref()) {
            if !owned.contains(&rule) {
                owned.push(rule);
            }
        }
    }
    owned
}

pub(super) fn records_enabled_mcpjson_server(value: &Value) -> bool {
    value["enabled_mcpjson_server"] == true
}

#[expect(
    clippy::too_many_arguments,
    reason = "maps Claude project enabledMcpjsonServers ownership transitions cleanly"
)]
fn apply_claude_mcpjson_approval(
    context: &Context,
    options: &Options,
    path: &std::path::Path,
    before: Option<&str>,
    edited: String,
    owned_enabled: bool,
    record_pending: bool,
    enable_server: bool,
) -> Result<(String, bool)> {
    if options.scope != Scope::Project {
        return Ok((edited, owned_enabled));
    }
    if options.remove || !enable_server {
        if owned_enabled {
            let (_, edited) = crate::document::list_item(
                &edited,
                "enabledMcpjsonServers",
                &context.product,
                false,
            )?;
            return Ok((edited, false));
        }
        return Ok((edited, false));
    }
    if let Some(raw) = before
        && let Ok(Value::Object(settings)) = serde_json::from_str::<Value>(raw)
    {
        let mut rejected = BTreeSet::new();
        crate::claude::collect_rejected_mcp_servers(&settings, &mut rejected)?;
        if rejected.contains(&context.product) {
            return Err(Error::Conflict(format!(
                "Claude Code rejects {} in {}; remove it from disabledMcpjsonServers or disabledMcpServers before setup",
                context.product,
                path.display()
            )));
        }
    }
    let (was, edited) =
        crate::document::list_item(&edited, "enabledMcpjsonServers", &context.product, true)?;
    if owned_enabled && !was && !record_pending && before.is_some() {
        return Err(Error::Conflict(format!(
            "Owned {} approval was removed from enabledMcpjsonServers in {}; resolve it manually or run setup with --remove",
            context.product,
            path.display()
        )));
    }
    Ok((edited, owned_enabled || !was))
}

pub(super) fn records_permission_selection(value: &Value) -> bool {
    value.is_array() || value.get("permission_rules").is_some()
}

/// The tools a Claude settings record offered, absent from older records.
pub(super) fn offered_tools(value: Option<&Value>) -> Option<Vec<String>> {
    serde_json::from_value(value?.get("tools")?.clone()).ok()
}

pub(super) fn setting_rules(value: Option<&Value>) -> Vec<String> {
    value
        .map(|v| {
            if v.is_array() {
                v
            } else {
                &v["permission_rules"]
            }
        })
        .and_then(|v| serde_json::from_value(v.clone()).ok())
        .unwrap_or_default()
}
