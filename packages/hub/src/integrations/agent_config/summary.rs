//! Outcome-oriented setup reports. Native documents remain explicit inspection.
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

const INSPECTION: &str = "hub setup --dry-run --details";
pub(super) const DEFERRED_NOTICE_PREFIX: &str = "Allow not published; ";

fn strings(value: &Value) -> impl Iterator<Item = &str> {
    value
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
}

pub(crate) fn report(review: Value, details: bool) -> Value {
    if details { review } else { compact(&review) }
}

/// One change line for creating the project configuration and registering this directory.
fn onboarding_change(onboarding: &Value) -> Option<&'static str> {
    match (
        onboarding["configuration"] == "create",
        onboarding["workspace"] == "register",
    ) {
        (true, true) => Some("Create hub.yml and register this directory as a workspace"),
        (true, false) => Some("Create hub.yml"),
        (false, true) => Some("Register this directory as a workspace"),
        (false, false) => None,
    }
}

/// Append Claude Code connection-approval changes and report any native writes.
fn claude_connection_approval_changes(review: &Value, changes: &mut Vec<String>) -> bool {
    let (mut added, mut withdrawn, mut adopted, mut forgotten) = (0, 0, 0, 0);
    for entry in review["entries"].as_array().into_iter().flatten() {
        if entry["connection_approval"] != true {
            continue;
        }
        match entry["action"].as_str() {
            Some("add") => added += 1,
            Some("remove") => withdrawn += 1,
            Some("adopt") => adopted += 1,
            Some("forget") => forgotten += 1,
            _ => {}
        }
    }
    if added > 0 {
        let servers = if added == 1 { "server" } else { "servers" };
        changes.push(format!(
            "Approve {added} published MCP {servers} for Claude Code"
        ));
    }
    for (count, verb) in [
        (withdrawn, "Withdraw"),
        (adopted, "Take ownership of"),
        (forgotten, "Forget"),
    ] {
        if count > 0 {
            let approvals = if count == 1 { "approval" } else { "approvals" };
            changes.push(format!(
                "{verb} {count} MCP connection {approvals} for Claude Code"
            ));
        }
    }
    added > 0 || withdrawn > 0
}

fn integration_changes(review: &Value) -> BTreeMap<&str, BTreeSet<&str>> {
    let mut integrations: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
    for entry in review["entries"].as_array().into_iter().flatten() {
        // A connection approval can change while the integration remains published.
        if entry["connection_approval"] == true {
            continue;
        }
        let verb = match entry["action"].as_str() {
            Some("unchanged" | "exact_match_unowned") => continue,
            Some("remove") => "Remove",
            Some("forget") => "Forget",
            _ => "Configure",
        };
        if let Some(server) = entry["server"].as_str() {
            integrations.entry(verb).or_default().insert(server);
        }
    }
    integrations
}

pub(crate) fn compact(review: &Value) -> Value {
    let integrations = integration_changes(review);
    let mut changes = Vec::new();
    let diagnostics = &review["unfinished_publication"]["diagnostics"];
    if review.get("entries").is_none() {
        match review["unfinished_publication"]["action"].as_str() {
            Some("discard") if diagnostics.is_array() => {
                changes.push("Keep current settings and retire the unfinished publication".into());
            }
            Some("discard") => changes.push(
                "Keep independently edited entries and retire the unfinished publication"
                    .to_owned(),
            ),
            Some("finish") => changes.push("Finish the interrupted setup".to_owned()),
            _ => {}
        }
    }
    if review.get("creates").is_some() {
        changes.push("Create Hub's agent configuration".to_owned());
    }
    changes.extend(onboarding_change(&review["onboarding"]).map(str::to_owned));
    for (verb, servers) in &integrations {
        let names = servers
            .iter()
            .take(5)
            .copied()
            .collect::<Vec<_>>()
            .join(", ");
        let more = servers.len().saturating_sub(5);
        changes.push(format!(
            "{verb} {} {}: {names}{}",
            servers.len(),
            if servers.len() == 1 {
                "integration"
            } else {
                "integrations"
            },
            if more == 0 {
                String::new()
            } else {
                format!(" and {more} more")
            }
        ));
    }
    // The scope follows the configuration it applies to.
    if review["approve_managed_workspaces"] == true {
        changes.push("Use this agent configuration in future managed workspaces".into());
    }
    if review["hooks_changed"] == true || review["approvals_changed"] == true {
        changes.push("Update integration hooks or host approval settings".into());
    }
    let approval_writes = claude_connection_approval_changes(review, &mut changes);
    let permission_notices_total = review["permission_notices"].as_array().map_or(0, Vec::len);
    let listed_servers: BTreeSet<_> = review["entries"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|entry| entry["server"].as_str())
        .collect();
    let notices: Vec<_> = strings(&review["permission_notices"])
        .filter(|notice| {
            // Per-server permission messages begin with the logical server ID.
            // Inventory-only notices remain available in the detailed review.
            integrations.is_empty()
                || notice.split_once(": ").is_none_or(|(server, _)| {
                    !listed_servers.contains(server)
                        || integrations
                            .values()
                            .any(|changed| changed.contains(server))
                })
        })
        .take(3)
        .collect();
    let deferred_shown = notices
        .iter()
        .filter(|notice| {
            notice
                .split_once(": ")
                .is_some_and(|(_, message)| message.starts_with(DEFERRED_NOTICE_PREFIX))
        })
        .count();
    let mut compact = json!({"root":review["root"], "scope":review["scope"], "agents":review["agents"],
        "changed":review["changed"] != false, "applied":review["applied"] == true, "changes":changes,
        "onboarding":review["onboarding"], "agents_skipped":review["agents_skipped"],
        "selected_servers":review["selected_servers"], "selected_agents":review["selected_agents"],
        "enforcement_notices":review["enforcement_notices"],
        "permission_notices":notices,
        "permission_notices_total":permission_notices_total,
        // Entries and their next actions stay in the detailed review.
        "deferred_allowances_total":review["deferred_allowances_total"],
        "deferred_allowances_shown":deferred_shown,
        "reload_required":review["applied"] == true && (!integrations.is_empty() || approval_writes),
        "inspection":INSPECTION});
    if diagnostics.is_array() {
        compact["recovery_diagnostics"] = diagnostics.clone();
    }
    compact
}

fn discard_review(review: &Value) -> String {
    let pending = &review["unfinished_publication"];
    let inspection = review["inspection"].as_str().unwrap_or(INSPECTION);
    if pending["diagnostics"].is_array() {
        let diagnostics = strings(&pending["diagnostics"])
            .collect::<Vec<_>>()
            .join("\n");
        return format!(
            "An earlier setup was interrupted.\n{diagnostics}\nKeep current settings and retire the unfinished changes.\nDetails: {inspection}"
        );
    }
    let edited = pending["changed"].as_array().map_or(0, Vec::len);
    let label = if edited == 1 { "entry" } else { "entries" };
    format!(
        "An earlier setup was interrupted.\nKeep {edited} edited {label} and retire the unfinished changes.\nDetails: {inspection}"
    )
}

pub(crate) fn human(review: &Value) -> String {
    if review["unfinished_publication"]["action"] == "discard" {
        return discard_review(review);
    }
    let value = if review.get("changes").is_some() {
        review.clone()
    } else {
        compact(review)
    };
    let target = if value["selected_agents"]
        .as_array()
        .is_some_and(|ids| !ids.is_empty())
    {
        &value["selected_agents"]
    } else {
        &value["agents"]
    };
    let agents = strings(target).collect::<Vec<_>>().join(", ");
    let mut lines = vec![format!(
        "Hub setup for {agents} in {}",
        value["root"].as_str().unwrap_or("this project")
    )];
    if value["applied"] == true {
        lines.push(
            if value["changed"] == true {
                "Setup complete."
            } else {
                "Already configured."
            }
            .into(),
        );
        if value["reload_required"] == true {
            lines.push(format!("Reload {agents} to load the integrations."));
        }
    } else {
        lines.extend(strings(&value["changes"]).map(|change| format!("  {change}")));
        lines.extend(strings(&value["recovery_diagnostics"]).map(str::to_owned));
        if value["changes"].as_array().is_some_and(Vec::is_empty) {
            lines.push("Already configured.".into());
        }
        let inspection = value["inspection"].as_str().unwrap_or(INSPECTION);
        lines.push(format!("Details: {inspection}"));
    }
    lines.extend(strings(&value["enforcement_notices"]).map(str::to_owned));
    lines.extend(strings(&value["permission_notices"]).map(str::to_owned));
    let notices_shown = value["permission_notices"].as_array().map_or(0, Vec::len) as u64;
    let more_notices = value["permission_notices_total"]
        .as_u64()
        .unwrap_or(0)
        .saturating_sub(notices_shown);
    let deferred_shown = value["deferred_allowances_shown"].as_u64().unwrap_or(0);
    let deferred_hidden = value["deferred_allowances_total"]
        .as_u64()
        .unwrap_or(0)
        .saturating_sub(deferred_shown);
    if deferred_hidden > 0 {
        let more = if deferred_shown > 0 { " more" } else { "" };
        let integrations = if deferred_hidden == 1 {
            "integration"
        } else {
            "integrations"
        };
        lines.push(format!(
            "Allow not published for {deferred_hidden}{more} {integrations} without a tool catalog; agents still ask for those tools. See details."
        ));
    }
    if more_notices > 0 {
        lines.push(format!(
            "{more_notices} more permission notices. See details."
        ));
    }
    let skipped = value["agents_skipped"].as_array().map_or(0, Vec::len);
    if skipped > 0 {
        lines.push(format!(
            "Skipped {skipped} unsupported agent(s); see details."
        ));
    }
    lines
        .join("\n")
        .chars()
        .flat_map(|c| {
            if c.is_control() && c != '\n' {
                c.escape_default().collect::<Vec<_>>()
            } else {
                vec![c]
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn claude_connection_approval_writes_are_reported_separately_from_integrations() {
        for (action, writes, message) in [
            (
                "remove",
                true,
                "Withdraw 1 MCP connection approval for Claude Code",
            ),
            (
                "add",
                true,
                "Approve 1 published MCP server for Claude Code",
            ),
            (
                "adopt",
                false,
                "Take ownership of 1 MCP connection approval for Claude Code",
            ),
            (
                "forget",
                false,
                "Forget 1 MCP connection approval for Claude Code",
            ),
        ] {
            let mut review = json!({
                "agents": ["claude"],
                "entries": [
                    {"server": "acme", "action": "unchanged"},
                    {"server": "acme", "action": action, "connection_approval": true},
                ],
            });
            let changes = compact(&review);
            assert_eq!(changes["changes"], json!([message]));
            assert_eq!(changes["reload_required"], false);

            review["applied"] = json!(true);
            assert_eq!(compact(&review)["reload_required"], writes);
        }
    }

    #[test]
    fn a_different_notice_for_the_same_server_does_not_count_as_a_shown_deferral() {
        let review = json!({
            "deferred_allowances_total": 1,
            "deferred_allowances": [{"server":"acme"}],
            "permission_notices": [
                "acme: A separate permission notice",
                "acme: Another permission notice",
                "acme: Additional permission notice",
                format!("acme: {DEFERRED_NOTICE_PREFIX}agents still ask")
            ]
        });
        let compact = compact(&review);
        assert_eq!(compact["deferred_allowances_shown"], 0);
        assert!(human(&compact).contains("Allow not published for 1 integration"));
    }

    #[test]
    fn shown_deferrals_count_even_when_the_detailed_entry_list_is_capped() {
        let servers: Vec<_> = (0..18)
            .map(|number| format!("server-{number:02}"))
            .collect();
        let entries: Vec<_> = servers
            .iter()
            .enumerate()
            .map(|(index, server)| {
                json!({"server":server,"action":if index < 16 { "unchanged" } else { "add" }})
            })
            .collect();
        let notices: Vec<_> = servers
            .iter()
            .map(|server| format!("{server}: {DEFERRED_NOTICE_PREFIX}agents still ask"))
            .collect();
        let compact = compact(&json!({
            "entries": entries,
            "deferred_allowances_total": 18,
            "deferred_allowances": &entries[..16],
            "permission_notices": notices,
        }));
        assert_eq!(compact["deferred_allowances_shown"], 2);
        assert!(human(&compact).contains("Allow not published for 16 more integrations"));
    }
}
