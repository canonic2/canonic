//! Shared status and doctor outcomes with project-bound recovery.
use crate::review::integrations::{
    connection_next_action,
    host_definition::{self, BOX, HUB},
};
use serde_json::{Value, json};
use std::path::Path;

type Notice = (String, &'static str, Value);

pub(in crate::review) fn project_action(
    project: &Value,
    server: &str,
    tool: &str,
    arguments: &Value,
    argv: &[&str],
) -> Value {
    let mut command = vec![json!("--project"), project.clone()];
    command.extend(argv.iter().map(|arg| json!(arg)));
    json!({"server":server,"tool":tool,"project":project,"arguments":arguments,
        "command":server,"argv":command})
}

pub(in crate::review) const RECONNECT: &str = "Ask the user to reconnect the Shield MCP server or restart the agent session, then check again.";

/// This server's version and the newer one hooks run.
pub(in crate::review) fn newer_shield(installed: &str) -> Value {
    json!({"running":env!("CARGO_PKG_VERSION"),"installed":installed})
}

/// Hooks and this server run different Shield versions.
pub(in crate::review) fn newer_shield_summary(versions: &Value) -> String {
    let version = |key: &str| versions[key].as_str().unwrap_or("another version");
    format!(
        "Shield {} is installed and decides hook requests, but this MCP session still runs Shield {}. Hooks can refuse requests this session reports as configured.",
        version("installed"),
        version("running")
    )
}

/// Reconnecting is outside every Shield tool, so no `next` action names it.
fn reconnect(versions: &Value) -> Notice {
    (newer_shield_summary(versions), RECONNECT, Value::Null)
}

/// Whether hooks enforce policy with a newer Shield than this server's.
pub(in crate::review) fn outdated(value: &Value) -> bool {
    value["newer_shield"].is_object() && value["enforcement"] != "disabled"
}

/// The summary, guidance and next action for policy files that do not load.
fn unavailable(
    files: &Value,
    doctor: bool,
    action: impl Fn(&'static str, &[&str]) -> Value,
) -> Notice {
    // Doctor is already the inspection; only status points to it.
    let inspect = || {
        if doctor {
            Value::Null
        } else {
            action("doctor", &["doctor"])
        }
    };
    match files["code"].as_str() {
        Some("missing_pack") => (
            "Shield policy is unavailable because a locked pack is missing.".into(),
            "Restore the locked pack artifacts.",
            action("pack_restore", &["pack", "restore"]),
        ),
        // Restarting or installing Shield is outside every Shield tool.
        Some("engine_mismatch") => (
            format!(
                "Shield policy is unavailable because {}.",
                files["error"]
                    .as_str()
                    .unwrap_or("a pack requires another Shield version")
            ),
            "Restart or reconnect the Shield MCP server or the agent session so it runs the installed Shield, or install a Shield that satisfies the pack's requirement.",
            Value::Null,
        ),
        Some("invalid_rule") => (
            format!(
                "Shield policy is unavailable because rule {} in {} is invalid.",
                files["rule"].as_str().unwrap_or("<invalid id>"),
                files["file"].as_str().unwrap_or("a rules file"),
            ),
            if doctor {
                "Repair or remove the named rule in its rules file."
            } else {
                "Repair or remove the named rule in its rules file. Use Shield doctor to inspect it."
            },
            inspect(),
        ),
        Some("invalid_file" | "invalid_pack") => (
            format!(
                "Shield policy is unavailable: {}.",
                files["error"]
                    .as_str()
                    .unwrap_or("a policy file is invalid")
            ),
            if files["immutable_artifact"] == true {
                "Update, re-add or remove the named pack through its configuration selection. Do not edit its cached artifact."
            } else {
                "Repair the named policy file, then run Shield doctor."
            },
            inspect(),
        ),
        _ => (
            "Shield policy is unavailable.".into(),
            if doctor {
                "Resolve the reported policy file problem."
            } else {
                "Use Shield doctor to inspect the policy file problem."
            },
            inspect(),
        ),
    }
}

pub(in crate::review) fn describe(value: &mut Value, doctor: bool) {
    let coverage = &value["coverage"];
    let project = &value["project_root"];
    let action = |tool: &'static str, argv: &[&str]| {
        project_action(project, "shield", tool, &json!({}), argv)
    };
    let pending =
        value["pending_setup"].is_object() || crate::review::integrations::setup_pending(coverage);
    let storage = &value["state_storage"];
    let unwritable = storage["writable"] == false;
    let (summary, guidance, next) = if unwritable {
        (
            format!(
                "{} Hook decisions that write Shield's state are refused until it can.",
                storage["detail"]
                    .as_str()
                    .unwrap_or("Shield could not write its project state.")
            ),
            storage["repair"].as_str().unwrap_or_default(),
            // Only doctor probes storage; its next step is the repair itself.
            Value::Null,
        )
    } else if outdated(value) {
        // Ahead of policy file errors: this older server may be what cannot
        // read them.
        reconnect(&value["newer_shield"])
    } else if value["policy_files"]["error"].is_string() {
        unavailable(&value["policy_files"], doctor, action)
    } else if value["enforcement"] == "disabled" {
        (
            "Shield enforcement is disabled. Protected controls remain guarded; policy and session modes have no effect.".into(),
            "Use enable to review turning enforcement back on.",
            action("enable", &["enable"]),
        )
    } else if pending {
        (
            "Previously approved Shield setup needs attention.".into(),
            "Review the interrupted setup with mcp_setup.",
            project_action(
                project,
                "shield",
                "mcp_setup",
                &json!({"pending":"review"}),
                &["mcp", "setup", "--pending", "review"],
            ),
        )
    } else if let Some(notice) = publisher_notice(value, doctor) {
        notice
    } else if value["repair_needed"] == true {
        if doctor {
            (
                "Shield agent configuration needs attention.".into(),
                "Review the named integration repair.",
                native_repair_action(value),
            )
        } else {
            (
                "Shield agent configuration needs attention.".into(),
                "Use Shield doctor for the repair action.",
                action("doctor", &["doctor"]),
            )
        }
    } else if value["runtime_state"] == "absent" {
        (
            "Shield has no local runtime state. Agent integration is unverified.".into(),
            "Use Shield setup to check and connect agents.",
            action("setup", &["setup"]),
        )
    } else if value["integration_state"] == "not-installed" {
        (
            "No Shield agent integration is configured.".into(),
            "Use Shield setup to connect an agent.",
            action("setup", &["setup"]),
        )
    } else if value["integration_state"] == "mcp-only" {
        (
            "Shield policy is enabled and MCP-only agent registrations are configured (no native hook enforcement).".into(),
            "",
            Value::Null,
        )
    } else {
        (
            "Shield policy is enabled and agent hooks are configured.".into(),
            "",
            Value::Null,
        )
    };
    let (summary, guidance, next) = match blocking_conflict(value, doctor, pending, &next) {
        Some((summary, guidance)) => {
            let next = if doctor {
                Value::Null
            } else {
                action("doctor", &["doctor"])
            };
            (summary, guidance, next)
        }
        None => (summary, guidance, next),
    };
    value["next_action"] = json!(guidance);
    value["summary"] = json!(summary);
    value["next"] = next;
    value["shield"] = json!({"version":env!("CARGO_PKG_VERSION"),"build":env!("SHIELD_BUILD")});
    value["enforcement_evidence"] = enforcement_evidence(value, unwritable);
    value["state"] = json!(state(value, unwritable, pending));
}

/// A conflict that would make the setup this outcome leads to refuse. Setup
/// refuses until a person resolves an entry of an agent it sets up, so naming
/// it as the next step would only return the same refusal.
fn blocking_conflict(
    value: &Value,
    doctor: bool,
    pending: bool,
    next: &Value,
) -> Option<(String, &'static str)> {
    // Its own next step, or for status the repair doctor names.
    let setup = if !doctor && next["tool"] == "doctor" && value["repair_needed"] == true {
        &native_repair_action(value)
    } else {
        next
    };
    // Removal writes no connection entries, so no entry can block it.
    let blocked = !pending
        && setup["server"] == "shield"
        && setup["tool"] == "mcp_setup"
        && setup["arguments"]["remove"] != true;
    blocked
        .then(|| connection_conflict(value, &setup["arguments"]["agents"]))
        .flatten()
}

/// The first MCP entry setup of `targets` would refuse to replace, with how
/// many more `coverage.mcp_connections` lists, and its owner's next step.
/// Setup without named agents, or of Hub, covers every agent's entries.
fn connection_conflict(value: &Value, targets: &Value) -> Option<(String, &'static str)> {
    let targets = targets
        .as_array()
        .filter(|targets| !targets.iter().any(|target| target == HUB.id));
    let mut conflicts = value["coverage"]["mcp_connections"]
        .as_array()?
        .iter()
        .filter(|row| row["conflict"] == true)
        .filter(|row| targets.is_none_or(|targets| targets.contains(&row["agent"])))
        .filter_map(|row| {
            Some((
                row["agent"].as_str()?,
                row["diagnostic"].as_str()?,
                row["configuration"].as_str()?,
            ))
        });
    let (agent, detail, configuration) = conflicts.next()?;
    let more = match conflicts.count() {
        0 => String::new(),
        more => format!(" {more} more in coverage.mcp_connections."),
    };
    Some((
        format!("Shield setup is blocked for {agent}. {detail}.{more}"),
        connection_next_action(configuration),
    ))
}

fn enforcement_evidence(value: &Value, unwritable: bool) -> Value {
    let coverage = &value["coverage"];
    let published = coverage["installed_integrations"]
        .as_array()
        .is_some_and(|rows| rows.iter().any(|row| row["status"] == "installed"))
        || coverage["legacy_interceptor"]["status"] == "installed";
    json!({
        "saved_policy":if value["policy_files"]["error"].is_string() {"unavailable"}
            else if value["enforcement"] == "disabled" {"disabled"} else {"enabled"},
        "published_hooks":if value["repair_needed"] == true && !unwritable && !value["policy_files"]["error"].is_string()
            || value["coverage"]["repair_needed"] == true {"needs_attention"}
            else if published {"configured"}
            else if value["runtime_state"] == "absent" {"unchecked"} else {"absent"},
        "host_loading":"unchecked",
        "interception":"unchecked"
    })
}

fn state(value: &Value, unwritable: bool, pending: bool) -> &'static str {
    if unwritable {
        "blocked"
    } else if outdated(value) {
        "attention"
    } else if value["policy_files"]["error"].is_string() {
        "blocked"
    } else if value["enforcement"] == "disabled" {
        "disabled"
    } else if pending {
        "interrupted"
    } else if value["next"]["server"] == "hub" {
        "publication_required"
    } else if value["repair_needed"] == true
        || value["checks"]
            .as_array()
            .is_some_and(|rows| !rows.is_empty())
    {
        "attention"
    } else if value["enforcement"] == "enabled"
        && value["policy_files"]["digest"].is_string()
        && value["enforcement_evidence"]["published_hooks"] == "configured"
        && value["next"].is_null()
    {
        "configured"
    } else if value["integration_state"] == "mcp-only" {
        "mcp_only"
    } else {
        "unconfigured"
    }
}

fn native_repair_action(value: &Value) -> Value {
    let mut arguments = value["repair_arguments"].clone();
    if !arguments.is_object() {
        let route = value["repair_route"].as_str().unwrap_or_default();
        arguments = route
            .strip_prefix("shield mcp setup --agent ")
            .map_or_else(|| json!({}), |agent| json!({"agents":[agent]}));
    }
    let mut argv = vec!["mcp", "setup"];
    for agent in arguments["agents"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
    {
        argv.extend(["--agent", agent]);
    }
    if arguments["repair"] == true {
        argv.push("--repair");
    }
    project_action(
        &value["project_root"],
        "shield",
        "mcp_setup",
        &arguments,
        &argv,
    )
}

fn publisher_notice(value: &Value, doctor: bool) -> Option<Notice> {
    let coverage = &value["coverage"];
    let host = &coverage["host_integration"];
    let project = &value["project_root"];
    if host["agent"] == BOX.id {
        let can_move = !cfg!(windows)
            && project
                .as_str()
                .is_some_and(|root| host_definition::configured(&HUB, Path::new(root)));
        let (guidance, arguments, argv) = if can_move {
            (
                "Review Shield setup to move the registration to Hub.",
                json!({"agents":[HUB.id]}),
                vec!["mcp", "setup", "--agent", HUB.id],
            )
        } else {
            (
                "Review removing the retired Shield definition before setting up a supported integration.",
                json!({"agents":[BOX.id], "remove":true}),
                vec!["mcp", "setup", "--remove", "--agent", BOX.id],
            )
        };
        return Some((
            "Shield has a retired publisher registration.".into(),
            guidance,
            project_action(project, "shield", "mcp_setup", &arguments, &argv),
        ));
    }
    hub_notice(value, project, doctor)
}

fn managed_hooks<'a>(coverage: &'a Value, manager: &str) -> (bool, Vec<&'a str>) {
    let mut hooks = coverage["installed_integrations"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|row| row["managed_by"] == manager)
        .peekable();
    let hooks_found = hooks.peek().is_some();
    let degraded_agents = hooks
        .filter(|row| row["status"] == "degraded")
        .filter_map(|row| row["agent"].as_str())
        .collect();
    (hooks_found, degraded_agents)
}

pub(in crate::review) fn hub_notice(
    value: &Value,
    project: &Value,
    doctor: bool,
) -> Option<Notice> {
    let coverage = &value["coverage"];
    let host = &coverage["host_integration"];
    if host["agent"] != "hub" {
        return None;
    }
    let definition = host.get("definition_status").unwrap_or(&host["status"]);
    let shield_repair = |summary| {
        (
            summary,
            "Review `shield --project <project> mcp setup --agent hub` or call Shield `mcp_setup` with `agents: [hub]`.",
            project_action(
                project,
                "shield",
                "mcp_setup",
                &json!({"agents":["hub"]}),
                &["mcp", "setup", "--agent", "hub"],
            ),
        )
    };
    if let Some(state @ ("missing" | "changed")) = definition.as_str() {
        return Some(shield_repair(format!(
            "Shield's Hub definition is {state}."
        )));
    }
    if let Some(detail) = host["binary_diagnostic"].as_str() {
        return Some(shield_repair(format!(
            "Shield's Hub definition is present. The {detail}."
        )));
    }
    let settings_drift: Vec<_> = host["agent_output_drift"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    if !settings_drift.is_empty() {
        return Some(shield_repair(format!(
            "Shield-owned agent settings need repair for {}.",
            settings_drift.join(", ")
        )));
    }
    if definition != "installed" {
        return None;
    }
    let (hooks_found, drift) = managed_hooks(coverage, "hub");
    if !drift.is_empty() {
        let mut argv = vec!["setup", "--repair-hooks", "--server", "shield"];
        for &agent in &drift {
            argv.extend(["--agent", agent]);
        }
        return Some((
            format!(
                "Hub-managed Shield hooks need repair for {}.",
                drift.join(", ")
            ),
            "Run `hub --project <project> setup --repair-hooks --server shield` with `--agent` for each named agent, or call Hub `setup` with the project, those agents, `servers: [shield]`, and `repair_hooks: true`.",
            project_action(
                project,
                "hub",
                "setup",
                &json!({"project":project,"repair_hooks":true,"servers":["shield"],"agents":drift}),
                &argv,
            ),
        ));
    }
    if host["status"] == "degraded" {
        let discovery_issues: Vec<_> = host["agent_discovery_issues"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .collect();
        let summary = if discovery_issues.is_empty() {
            "Shield found its Hub definition and reported degraded integration coverage.".into()
        } else {
            format!(
                "Shield reported MCP discovery problems for {}.",
                discovery_issues.join(", ")
            )
        };
        let (guidance, next) = if doctor {
            ("Inspect the reported coverage diagnostics.", Value::Null)
        } else {
            (
                "Use Shield doctor to inspect the coverage diagnostics.",
                project_action(project, "shield", "doctor", &json!({}), &["doctor"]),
            )
        };
        return Some((summary, guidance, next));
    }
    (!hooks_found && value["repair_needed"] != true).then(|| {
        hub_publication(
            project,
            "Shield's Hub definition is present. Shield found no published Shield hooks.",
        )
    })
}

pub(in crate::review) fn hub_publication(project: &Value, summary: &str) -> Notice {
    if project.as_str().is_some_and(|root| {
        !crate::agents::hub_workspace::selected_agents(Path::new(root)).is_empty()
    }) {
        return (
            summary.into(),
            "Review publication with hub setup --server shield.",
            project_action(
                project,
                "hub",
                "setup",
                &json!({"project":project, "servers":["shield"]}),
                &["setup", "--server", "shield"],
            ),
        );
    }
    (
        summary.into(),
        "Run `hub --project <project> setup` without agent or server filters, or call Hub `setup` with only the project.",
        project_action(
            project,
            "hub",
            "setup",
            &json!({"project":project}),
            &["setup"],
        ),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn connection_conflicts_block_only_setup_of_their_agent() {
        let value = json!({"coverage":{"mcp_connections":[
            {"agent":"codex","configuration":"edited","conflict":true,
             "diagnostic":"MCP alias 'acme' in .codex/config.toml is not the reviewed connection"},
            {"agent":"claude","configuration":"missing"},
        ]}});
        assert!(connection_conflict(&value, &json!(["claude"])).is_none());
        for targets in [json!(["claude", "codex"]), json!(["hub"]), Value::Null] {
            let (summary, action) = connection_conflict(&value, &targets).unwrap();
            assert!(summary.starts_with("Shield setup is blocked for codex. MCP alias 'acme'"));
            assert_eq!(action, connection_next_action("edited"));
        }
    }

    #[test]
    fn source_only_status_keeps_registration_unverified() {
        use assert_fs::prelude::*;

        let root = assert_fs::TempDir::new().unwrap();
        root.child(".shield/config.yml")
            .write_str("schema_version: 1\npacks: []\n")
            .unwrap();
        let status = super::super::source_status(root.path(), false);
        assert_eq!(status["runtime_state"], "absent");
        assert_eq!(status["coverage"]["tool_interception"], "unchecked");
        assert_eq!(
            status["enforcement_evidence"]["published_hooks"],
            "unchecked"
        );
        assert_eq!(status["next"]["tool"], "setup");
        assert!(!root.path().join(".shield/state").exists());
    }

    #[test]
    fn diagnostics_route_unpublished_hub_and_distinguish_live_evidence() {
        let mut report = json!({"project_root":"/srv/acme","enforcement":"enabled",
            "policy_files":{"digest":"acme"},"integration_state":"defined-for-hub",
            "coverage":{"host_integration":{"agent":"hub","status":"installed"}}});
        describe(&mut report, false);
        assert_eq!(report["next"]["server"], "hub");
        assert_eq!(report["next"]["tool"], "setup");
        assert_eq!(report["next"]["arguments"], json!({"project":"/srv/acme"}));
        assert_eq!(
            report["next"]["argv"],
            json!(["--project", "/srv/acme", "setup"])
        );
        assert!(
            report["summary"]
                .as_str()
                .unwrap()
                .contains("found no published Shield hooks")
        );
        assert!(
            report["next_action"]
                .as_str()
                .unwrap()
                .contains("without agent or server filters")
        );
        assert_eq!(report["enforcement_evidence"]["published_hooks"], "absent");

        report["integration_state"] = json!("installed");
        report["coverage"]["installed_integrations"] =
            json!([{"agent":"codex","managed_by":"hub","status":"installed"}]);
        describe(&mut report, true);
        assert!(report["next"].is_null());
        assert_eq!(
            report["enforcement_evidence"],
            json!({"saved_policy":"enabled",
            "published_hooks":"configured","host_loading":"unchecked","interception":"unchecked"})
        );

        report["enforcement"] = json!("disabled");
        describe(&mut report, false);
        assert_eq!(report["enforcement_evidence"]["saved_policy"], "disabled");
        assert_eq!(
            report["enforcement_evidence"]["published_hooks"],
            "configured"
        );
        assert_eq!(report["next"]["tool"], "enable");
        assert_eq!(
            report["next"]["argv"],
            json!(["--project", "/srv/acme", "enable"])
        );
    }

    #[test]
    fn retired_publisher_offers_a_recovery_supported_by_the_project() {
        let root = assert_fs::TempDir::new().unwrap();
        for doctor in [false, true] {
            let mut report = json!({"project_root":root.path(),"enforcement":"enabled",
                "coverage":{"host_integration":{"agent":BOX.id,"status":"installed"}}});
            describe(&mut report, doctor);
            assert_eq!(report["next"]["server"], "shield");
            assert_eq!(
                report["next"]["arguments"],
                json!({"agents":[BOX.id],"remove":true})
            );
        }
        if !cfg!(windows) {
            std::fs::create_dir(root.path().join(".hub")).unwrap();
            std::fs::write(root.path().join(".hub/config.yml"), "schema_version: 1\n").unwrap();
            let mut report = json!({"project_root":root.path(),"enforcement":"enabled",
                "coverage":{"host_integration":{"agent":BOX.id,"status":"installed"}}});
            describe(&mut report, true);
            assert_eq!(report["next"]["arguments"], json!({"agents":[HUB.id]}));
        }
    }

    #[test]
    fn hub_hook_repair_selects_only_degraded_hub_agents() {
        for host in [
            json!({"agent":"hub","status":"installed"}),
            json!({"agent":"hub","status":"degraded","definition_status":"installed"}),
        ] {
            let report = json!({"project_root":"/srv/acme","enforcement":"enabled","repair_needed":true,
            "integration_state":"degraded","coverage":{"host_integration":host,"installed_integrations":[
                {"agent":"claude","managed_by":"hub","status":"degraded"},
                {"agent":"codex","managed_by":"hub","status":"installed"},
                {"agent":"opencode","status":"degraded"}
            ]}});
            for doctor in [false, true] {
                let mut report = report.clone();
                describe(&mut report, doctor);
                let summary = report["summary"].as_str().unwrap();
                assert!(
                    summary.contains("hooks") && summary.contains("claude"),
                    "{report}"
                );
                assert!(
                    !summary.contains("codex") && !summary.contains("opencode"),
                    "{report}"
                );
                assert_eq!(
                    report["next"],
                    json!({"server":"hub","tool":"setup","project":"/srv/acme",
                    "arguments":{"project":"/srv/acme","agents":["claude"],"servers":["shield"],"repair_hooks":true},
                    "command":"hub","argv":["--project","/srv/acme","setup","--repair-hooks","--server","shield","--agent","claude"]})
                );
            }
        }
    }

    #[test]
    fn a_newer_installed_shield_outranks_policy_errors_but_not_disabled_enforcement() {
        let report = json!({"project_root":"/srv/acme","enforcement":"enabled",
            "newer_shield":{"running":"1.0.0","installed":"2.0.0"},
            "policy_files":{"error":"a policy file is invalid"}});
        let mut unreadable = report.clone();
        describe(&mut unreadable, false);
        assert_eq!(unreadable["state"], "attention", "{unreadable}");
        assert_eq!(unreadable["next_action"], RECONNECT);
        assert!(unreadable["next"].is_null(), "{unreadable}");

        let mut disabled = report;
        disabled["enforcement"] = json!("disabled");
        disabled["policy_files"] = json!({"digest":"digest"});
        describe(&mut disabled, false);
        assert_eq!(disabled["state"], "disabled", "{disabled}");
        assert_eq!(disabled["next"]["tool"], "enable", "{disabled}");
    }

    #[test]
    fn unattributed_hub_degradation_routes_to_inspection_without_guessing_a_repair() {
        let mut report = json!({"project_root":"/srv/acme","enforcement":"enabled","repair_needed":true,
            "integration_state":"degraded","coverage":{"host_integration":{
                "agent":"hub","status":"degraded","definition_status":"installed"}}});
        describe(&mut report, false);
        assert!(
            report["summary"]
                .as_str()
                .unwrap()
                .contains("degraded integration coverage")
        );
        assert_eq!(report["next"]["server"], "shield");
        assert_eq!(report["next"]["tool"], "doctor");
        describe(&mut report, true);
        assert!(report["next"].is_null(), "{report}");

        report["coverage"]["host_integration"]["agent_discovery_issues"] = json!(["codex"]);
        describe(&mut report, true);
        let summary = report["summary"].as_str().unwrap();
        assert!(summary.contains("MCP discovery") && summary.contains("codex"));
        assert!(report["next"].is_null(), "{report}");
    }
}
