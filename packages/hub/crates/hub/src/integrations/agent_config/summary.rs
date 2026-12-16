//! Outcome-oriented setup reports. Native documents remain explicit inspection.
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;

use super::publication::projection::ATTRIBUTION;

const INSPECTION: &str = "hub setup --dry-run --details";

pub(super) fn strings(value: &Value) -> impl Iterator<Item = &str> {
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

/// Append one line per kind of change to Claude Code's `attribution` keys and
/// report any native writes.
fn attribution_changes(review: &Value, changes: &mut Vec<String>) -> bool {
    // Each line, and whether it writes the settings file.
    let mut lines = BTreeMap::<_, Vec<_>>::new();
    for entry in review["entries"].as_array().into_iter().flatten() {
        if entry["server"] != ATTRIBUTION {
            continue;
        }
        let line = match entry["action"].as_str() {
            Some("add" | "update") => ("Turn off Claude Code attribution", true),
            Some("remove") => ("Restore Claude Code attribution", true),
            Some("forget") => ("Leave Claude Code attribution as it is", false),
            Some("adopt") => ("Take ownership of Claude Code attribution", false),
            _ => continue,
        };
        lines
            .entry(line)
            .or_default()
            .extend(entry["alias"].as_str());
    }
    let writes = lines.keys().any(|(_, writes)| *writes);
    for ((line, _), aliases) in lines {
        changes.push(format!("{line}: {}", aliases.join(", ")));
    }
    writes
}

#[derive(Default)]
struct IntegrationChanges<'a> {
    configure: BTreeSet<&'a str>,
    remove: BTreeSet<&'a str>,
    forget: BTreeSet<&'a str>,
}

fn integration_changes(review: &Value) -> BTreeMap<&str, IntegrationChanges<'_>> {
    let mut integrations = BTreeMap::<_, IntegrationChanges<'_>>::new();
    for entry in review["entries"].as_array().into_iter().flatten() {
        // A connection approval can change while the integration remains
        // published; attribution is a setting with its own lines.
        if entry["connection_approval"] == true || entry["server"] == ATTRIBUTION {
            continue;
        }
        let Some(server) = entry["server"].as_str() else {
            continue;
        };
        let destination = entry["destination"].as_str().unwrap_or_default();
        let targets = match entry["action"].as_str() {
            Some("unchanged" | "exact_match_unowned") => continue,
            Some("remove") => &mut integrations.entry(server).or_default().remove,
            Some("forget") => &mut integrations.entry(server).or_default().forget,
            _ => &mut integrations.entry(server).or_default().configure,
        };
        targets.insert(destination);
    }
    for targets in integrations.values_mut() {
        targets
            .remove
            .retain(|destination| !targets.configure.contains(destination));
    }
    integrations
}

fn append_integration_changes(
    integrations: &BTreeMap<&str, IntegrationChanges<'_>>,
    changes: &mut Vec<String>,
) {
    let mut groups = BTreeMap::<_, Vec<_>>::new();
    let mut mixed = 0;
    for (&server, targets) in integrations {
        let actions = [
            ("Configure", "in", &targets.configure),
            ("Remove", "from", &targets.remove),
            ("Forget", "in", &targets.forget),
        ];
        let mut active = actions
            .into_iter()
            .filter(|(_, _, targets)| !targets.is_empty());
        let (verb, relation, destinations) = active.next().expect("integration has a change");
        let Some(second) = active.next() else {
            groups.entry(verb).or_default().push(server);
            continue;
        };
        mixed += 1;
        if mixed <= 5 {
            let list =
                |targets: &BTreeSet<&str>| targets.iter().copied().collect::<Vec<_>>().join(", ");
            let mut line = format!("{verb} {server} {relation} {}", list(destinations));
            for (verb, relation, destinations) in std::iter::once(second).chain(active) {
                let action = if verb == "Forget" {
                    "forget ownership"
                } else {
                    "remove"
                };
                write!(line, " and {action} {relation} {}", list(destinations))
                    .expect("writing to a String cannot fail");
            }
            changes.push(line);
        }
    }
    if mixed > 5 {
        changes.push(format!(
            "Change {} more integrations in multiple ways",
            mixed - 5
        ));
    }
    for (verb, servers) in groups {
        let names = servers
            .iter()
            .take(5)
            .copied()
            .collect::<Vec<_>>()
            .join(", ");
        let more = servers.len().saturating_sub(5);
        let label = if servers.len() == 1 {
            "integration"
        } else {
            "integrations"
        };
        let suffix = if more == 0 {
            String::new()
        } else {
            format!(" and {more} more")
        };
        changes.push(format!("{verb} {} {label}: {names}{suffix}", servers.len()));
    }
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
    for path in strings(&review["restored_files"]) {
        changes.push(format!("Recreate {path} with Hub's entries"));
    }
    if let Some(files) = review["restored_entries"].as_object() {
        for (path, count) in files {
            let noun = if count == 1 { "entry" } else { "entries" };
            changes.push(format!("Restore {count} missing Hub {noun} in {path}"));
        }
        if review["applied"] != true {
            changes.push("Cancel to leave files untouched. For a lasting removal, change the source configuration.".into());
            if files.contains_key(".claude/settings.local.json") {
                changes.push("Reject servers with disabledMcpjsonServers. Set attribution.commit or attribution.pr to true to keep Claude defaults.".into());
            }
        }
    }
    append_integration_changes(&integrations, &mut changes);
    // The scope follows the configuration it applies to.
    if review["approve_managed_workspaces"] == true {
        changes.push("Use this agent configuration in future managed workspaces".into());
    }
    if review["hooks_changed"] == true || review["approvals_changed"] == true {
        changes.push("Update integration hooks or host approval settings".into());
    }
    if review["repairing_hooks"] == true {
        changes.push(
            "Remove duplicate inherited hook callbacks and preserve unrelated handlers".into(),
        );
    }
    let approval_writes = claude_connection_approval_changes(review, &mut changes);
    let attribution_writes = attribution_changes(review, &mut changes);
    if review["agents_changed"] == true && changes.is_empty() {
        changes.push("Update selected agents".into());
    }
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
                    !listed_servers.contains(server) || integrations.contains_key(server)
                })
        })
        .take(3)
        .collect();
    let mut compact = json!({"root":review["root"], "scope":review["scope"], "agents":review["agents"],
        "changed":review["changed"] != false, "applied":review["applied"] == true, "changes":changes,
        "onboarding":review["onboarding"], "agents_skipped":review["agents_skipped"],
        "servers_skipped":review["servers_skipped"],
        "selected_servers":review["selected_servers"], "selected_agents":review["selected_agents"],
        "enforcement_notices":review["enforcement_notices"],
        "permission_notices":notices,
        "permission_notices_total":permission_notices_total,
        "reload_required":review["applied"] == true
            && (!integrations.is_empty() || approval_writes || attribution_writes),
        "inspection":review["inspection"].as_str().unwrap_or(INSPECTION)});
    if let Some(removed) = review.get("removed_agents") {
        compact["removed_agents"] = removed.clone();
    }
    if review["hook_reconciliation_required"] == true {
        compact["hook_reconciliation_required"] = json!(true);
    }
    if review["requires_confirmation"] == true {
        compact["requires_confirmation"] = json!(true);
    }
    if diagnostics.is_array() {
        compact["recovery_diagnostics"] = diagnostics.clone();
    }
    if let Some(shield) = review.get("shield") {
        compact["shield"] = shield.clone();
    }
    if let Some(access) = review.get("directory_access") {
        compact["directory_access"] = access.clone();
    }
    compact
}

/// The lines for workspace directory access, when setup changed or couldn't
/// change it.
fn directory_access_lines(access: &Value) -> Vec<String> {
    let mut lines = Vec::new();
    let names = |field: &str| strings(&access[field]).collect::<Vec<_>>().join(", ");
    let changed = names("changed");
    if !changed.is_empty() {
        lines.push(format!(
            "Updated access to the project's other workspaces for {changed}."
        ));
    }
    let restart = names("restart");
    if !restart.is_empty() {
        lines.push(format!("Restart {restart} to load it."));
    }
    if let Some(errors) = access["errors"].as_object() {
        lines.extend(errors.iter().filter_map(|(agent, error)| {
            error
                .as_str()
                .map(|error| format!("Workspace access for {agent} not updated: {error}"))
        }));
    }
    lines
}

/// Shield cannot collect interactive approval from Hub's JSON invocation.
/// Keep the original diagnostic for structured clients.
fn needs_shield_review(shield: &Value) -> bool {
    matches!(
        shield["status"].as_str(),
        Some("setup_required" | "review_required")
    ) && shield["next_action"]["tool"] == "setup"
        && shield["next_action"]["server"] == "shield"
        && matches!(
            shield["error"]["code"].as_str(),
            Some("invalid-review" | "invalid")
        )
        && shield["error"]["message"].as_str().is_some_and(|message| {
            let message = message.trim_end_matches('.');
            message
                .strip_prefix("invalid review input or state: ")
                .unwrap_or(message)
                == "JSON is read-only; run this command interactively"
        })
}

/// No Shield step is pending: the folder doesn't use Shield or it is configured.
fn shield_settled(shield: &Value) -> bool {
    shield.is_null() || shield["status"] == "configured"
}

pub(crate) fn quiet(value: &Value) -> bool {
    value["changed"] == false
        && value["reload_required"] != true
        && shield_settled(&value["shield"])
        && value["requires_confirmation"] != true
        && value["hook_reconciliation_required"] != true
        && value["removed_agents"].is_null()
        && value["permission_notices_total"]
            .as_u64()
            .unwrap_or_default()
            == 0
        && directory_access_lines(&value["directory_access"]).is_empty()
        && strings(&value["enforcement_notices"]).all(|notice| {
            notice == super::publication::SHIELD_AUTHORITY_NOTICE
                && value["shield"]["status"] == "configured"
        })
        && value["servers_skipped"].as_array().is_none_or(|skips| {
            skips.is_empty()
                || (value["selected_servers"].is_null()
                    && value["selected_agents"].is_null()
                    && skips.iter().all(|skip| {
                        skip["reason"]
                            .as_str()
                            .is_some_and(|reason| reason.starts_with("NativeOAuth — "))
                    }))
        })
        && [
            "changes",
            "recovery_diagnostics",
            "permission_notices",
            "agents_skipped",
        ]
        .iter()
        .all(|key| value[*key].as_array().is_none_or(Vec::is_empty))
}

/// The line for Shield's part of setup, when the folder uses Shield.
fn shield_line(shield: &Value) -> Option<String> {
    if needs_shield_review(shield) {
        let command = shield["next_action"]["command"]
            .as_str()
            .unwrap_or("shield setup");
        let status = if shield["status"] == "review_required" {
            "Shield is active and needs your review."
        } else {
            "Shield needs your review. Enforcement is unverified."
        };
        return Some(format!("{status} Run `{command}` in a terminal."));
    }
    Some(match shield["status"].as_str() {
        Some("configured") => "Shield set up.".to_owned(),
        Some(_) => format!(
            "{}.{} Next: {}",
            shield["message"].as_str().unwrap_or("Shield isn't set up"),
            shield_error(&shield["error"]),
            shield["next_action"]["command"]
                .as_str()
                .unwrap_or("shield setup")
        ),
        None if shield["setup"] == "after_publication" => {
            "  Set up Shield after publication".into()
        }
        None => return None,
    })
}

/// Shield's own error as a sentence with a leading space; empty without one.
fn shield_error(error: &Value) -> String {
    let Some(code) = error["code"].as_str() else {
        return String::new();
    };
    match error["message"].as_str().unwrap_or_default() {
        "" => format!(" Shield's error: {code}."),
        message => format!(
            " Shield's error ({code}): {}.",
            message.trim_end_matches('.')
        ),
    }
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
    let removing = value["removed_agents"].is_array();
    let shield_settled = shield_settled(&value["shield"]);
    let target = if removing {
        &value["removed_agents"]
    } else if value["selected_agents"]
        .as_array()
        .is_some_and(|ids| !ids.is_empty())
    {
        &value["selected_agents"]
    } else {
        &value["agents"]
    };
    let agents = strings(target).collect::<Vec<_>>().join(", ");
    if quiet(&value) && !agents.is_empty() {
        return format!("Already configured for {agents}.");
    }
    let root = value["root"].as_str().unwrap_or("this project");
    let mut lines = vec![match (removing, agents.is_empty()) {
        (true, true) => format!("Remove Hub integrations in {root}"),
        (true, false) => format!("Remove Hub integrations for {agents} in {root}"),
        (false, _) => format!("Hub setup for {agents} in {root}"),
    }];
    if value["hook_reconciliation_required"] == true {
        let scope = if value["scope"] == "user" {
            " --scope user"
        } else {
            ""
        };
        lines.push(format!(
            "Review inherited hooks with `hub setup{scope} --repair-hooks` in {root}."
        ));
    }
    if value["applied"] == true {
        lines.push(
            if removing {
                "Hub entries removed."
            } else if !shield_settled {
                "Hub integrations are configured."
            } else if value["changed"] == true {
                "Setup complete."
            } else {
                "Already configured."
            }
            .into(),
        );
        if value["reload_required"] == true {
            lines.push(format!("Reload {agents} to load the integrations."));
        }
        lines.extend(directory_access_lines(&value["directory_access"]));
        lines.extend(shield_line(&value["shield"]));
    } else {
        lines.extend(strings(&value["changes"]).map(|change| format!("  {change}")));
        lines.extend(strings(&value["recovery_diagnostics"]).map(str::to_owned));
        lines.extend(shield_line(&value["shield"]));
        if value["changes"].as_array().is_some_and(Vec::is_empty)
            && value["hook_reconciliation_required"] != true
            && shield_settled
            && !removing
        {
            lines.push("Already configured.".into());
        }
        let inspection = value["inspection"].as_str().unwrap_or(INSPECTION);
        lines.push(format!("Details: {inspection}"));
    }
    lines.extend(
        strings(&value["enforcement_notices"])
            .filter(|notice| {
                value["shield"]["status"].is_null()
                    || *notice != super::publication::SHIELD_AUTHORITY_NOTICE
            })
            .map(str::to_owned),
    );
    lines.extend(strings(&value["permission_notices"]).map(str::to_owned));
    let notices_shown = value["permission_notices"].as_array().map_or(0, Vec::len) as u64;
    let more_notices = value["permission_notices_total"]
        .as_u64()
        .unwrap_or(0)
        .saturating_sub(notices_shown);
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
    if let Some(skipped_servers) = value["servers_skipped"].as_array() {
        for skip in skipped_servers.iter().take(3) {
            if let (Some(server), Some(agent), Some(reason)) = (
                skip["server"].as_str(),
                skip["agent"].as_str(),
                skip["reason"].as_str(),
            ) {
                if reason.starts_with("NativeOAuth — ") {
                    lines.push(format!(
                        "Skipped {server} on {agent}: this agent needs a shared Hub login."
                    ));
                } else {
                    lines.push(format!("Skipped {server} on {agent}: {reason}"));
                }
            }
        }
        if skipped_servers.len() > 3 {
            lines.push(format!(
                "{} more skipped server(s); see details.",
                skipped_servers.len() - 3
            ));
        }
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
    fn removal_names_previous_agents_and_never_claims_ready() {
        let review = json!({"root":"/project","agents":[],"removed_agents":["claude","agy"],
            "entries":[],"applied":false,"changed":true});
        let text = human(&review);
        assert!(text.contains("for claude, agy in /project"), "{text}");
        assert!(!text.contains("Already configured"));
    }

    #[test]
    fn quiet_repeat_keeps_blockers_visible() {
        let mut report = json!({"changed":false,"agents":["codex"],"changes":[]});
        assert_eq!(human(&report), "Already configured for codex.");
        report["servers_skipped"] = json!([{"agent":"codex","server":"acme","reason":"login"}]);
        assert!(!quiet(&report));
        report["servers_skipped"][0]["reason"] = json!("NativeOAuth — unavailable");
        assert!(quiet(&report));
        report["selected_servers"] = json!(["acme"]);
        assert!(!quiet(&report));
    }

    #[test]
    fn mixed_integration_changes_keep_other_servers_in_their_action_groups() {
        let mut review = json!({
            "entries": [
                {"server": "a", "action": "add", "destination": ".mcp.json"},
                {"server": "b", "action": "add", "destination": ".mcp.json"},
                {"server": "b", "action": "remove", "destination": ".codex/config.toml"},
                {"server": "c", "action": "remove", "destination": ".codex/config.toml"}
            ]
        });
        let mixed = "Configure b in .mcp.json and remove from .codex/config.toml";
        assert_eq!(
            compact(&review)["changes"],
            json!([
                mixed,
                "Configure 1 integration: a",
                "Remove 1 integration: c"
            ])
        );
        review["entries"].as_array_mut().unwrap().pop();
        assert_eq!(
            compact(&review)["changes"],
            json!([mixed, "Configure 1 integration: a"])
        );
    }

    #[test]
    fn replacing_a_hook_group_in_one_destination_is_a_configuration_update() {
        let review = json!({
            "entries": [
                {"server": "a", "action": "add", "destination": ".codex/hooks.json"},
                {"server": "a", "action": "remove", "destination": ".codex/hooks.json"}
            ],
            "hooks_changed": true,
        });
        assert_eq!(
            compact(&review)["changes"],
            json!([
                "Configure 1 integration: a",
                "Update integration hooks or host approval settings"
            ])
        );
    }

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
    fn attribution_changes_are_named_per_setting_rather_than_as_integrations() {
        let entry = |action: &str, alias: &str| {
            json!({"server": ATTRIBUTION, "action": action, "alias": alias,
                "destination": ".claude/settings.local.json"})
        };
        let mut review = json!({"entries": [
            {"server": "acme", "action": "add", "destination": ".mcp.json"},
            entry("remove", "commit"),
            entry("add", "pr"),
        ]});
        assert_eq!(
            compact(&review)["changes"],
            json!([
                "Configure 1 integration: acme",
                "Restore Claude Code attribution: commit",
                "Turn off Claude Code attribution: pr"
            ])
        );
        review = json!({"applied": true, "entries": [entry("forget", "pr")]});
        let kept = compact(&review);
        assert_eq!(
            kept["changes"],
            json!(["Leave Claude Code attribution as it is: pr"])
        );
        assert_eq!(kept["reload_required"], false);
        review["entries"] = json!([entry("add", "commit"), entry("add", "pr")]);
        let added = compact(&review);
        assert_eq!(
            added["changes"],
            json!(["Turn off Claude Code attribution: commit, pr"])
        );
        assert_eq!(added["reload_required"], true);
    }

    #[test]
    fn setup_repair_gives_one_scoped_shield_review_step() {
        let mut review = json!({
            "applied": true, "changed": true, "agents":["claude","codex"],
            "enforcement_notices":[super::super::publication::SHIELD_AUTHORITY_NOTICE, "Other notice"],
            "shield": {"status":"setup_required", "next_action":{"command":"shield --project '/acme project' setup", "tool":"setup", "server":"shield"},
                "error":{"code":"invalid-review","message":"invalid review input or state: JSON is read-only; run this command interactively"}}
        });
        let text = human(&review);
        assert_eq!(
            text.matches("shield --project '/acme project' setup")
                .count(),
            1
        );
        assert!(
            text.contains("unverified") && text.contains("Other notice"),
            "{text}"
        );
        assert!(
            !text.contains("JSON")
                && !text.contains("Setup complete")
                && !text.contains("shield doctor"),
            "{text}"
        );
        assert_eq!(compact(&review)["shield"], review["shield"]);
        review["shield"]["status"] = json!("review_required");
        assert!(human(&review).contains("Shield is active"));
        review["shield"]["error"]["message"] = json!("Invalid policy");
        assert!(human(&review).contains("Invalid policy"));
    }

    #[test]
    fn the_shield_line_carries_shields_error_when_it_gave_one() {
        let mut shield = json!({"status": "review_required", "message": "Shield stopped",
            "next_action": {"command": "shield --project /acme setup"}});
        let line = |shield: &Value| shield_line(shield).unwrap();
        assert_eq!(
            line(&shield),
            "Shield stopped. Next: shield --project /acme setup"
        );
        shield["error"] = json!({"code": "invalid-review", "message": "JSON is read-only."});
        assert_eq!(
            line(&shield),
            "Shield stopped. Shield's error (invalid-review): JSON is read-only. Next: shield --project /acme setup"
        );
        shield["error"]["message"] = json!("");
        assert_eq!(
            line(&shield),
            "Shield stopped. Shield's error: invalid-review. Next: shield --project /acme setup"
        );
    }

    #[test]
    fn skipped_servers_appear_in_compact_and_human_summaries() {
        let review = json!({
            "root": "/tmp/acme",
            "scope": "project",
            "agents": ["claude", "agy"],
            "entries": [],
            "servers_skipped": [
                {"server": "slack", "agent": "agy", "reason": "NativeOAuth — no reviewed evidence for this host"},
                {"server": "a", "agent": "agy", "reason": "Http — unavailable"},
                {"server": "b", "agent": "agy", "reason": "Http — unavailable"},
                {"server": "c", "agent": "agy", "reason": "Http — unavailable"},
            ],
        });
        let compact = compact(&review);
        assert_eq!(compact["servers_skipped"].as_array().unwrap().len(), 4);
        let text = human(&compact);
        assert!(
            text.contains("Skipped slack on agy: this agent needs a shared Hub login."),
            "{text}"
        );
        assert!(
            text.contains("1 more skipped server(s); see details."),
            "{text}"
        );
    }
}
