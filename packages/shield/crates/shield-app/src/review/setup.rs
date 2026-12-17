//! The project setup defaults shared by the CLI and MCP.
use super::{Error, integrations, integrations::host_definition, project};
use serde_json::{Value, json};
use std::path::Path;

pub(crate) const TOOL: &str = "setup";
pub(crate) const DESCRIPTION: &str = "Set up or repair Shield for this connection's project. Reuse saved integration choices or detect the project's publisher or agent. Select a profile to add Baseline to a new project. Changes require human confirmation; unchanged setup does not.";

pub(crate) fn schema() -> Value {
    let ids: Vec<_> = integrations::integration_ids().collect();
    json!({"type":"object","additionalProperties":false,"properties":{
        "agents":{"type":"array","minItems":1,"maxItems":64,"uniqueItems":true,"items":{"type":"string","enum":ids}},
        "profile":{"type":"string","enum":["loose","recommended","strict"],"description":"Select Baseline and its profile for a new project."}
    }})
}

pub(crate) fn first_run_target_allowed(project: &Path, home: Option<&Path>) -> bool {
    project.parent().is_some()
        && home.is_none_or(|home| {
            home.canonicalize()
                .is_ok_and(|home| !home.starts_with(project))
        })
}

pub(crate) fn operator_action(root: &Path, arguments: &Value) -> Value {
    let mut argv = vec![json!("--project"), json!(root), json!("setup")];
    for agent in arguments["agents"].as_array().into_iter().flatten() {
        argv.extend([json!("--agent"), agent.clone()]);
    }
    if let Some(profile) = arguments.get("profile") {
        argv.extend([json!("--profile"), profile.clone()]);
    }
    json!({"command":"shield","argv":argv})
}

pub(crate) fn agents(
    root: &Path,
    metadata: &Value,
    requested: &[String],
    connected: Option<&str>,
) -> Result<Vec<String>, Error> {
    if !requested.is_empty() {
        return Ok(requested.to_vec());
    }
    if let Some(saved) = saved_agents(root, metadata)? {
        return if saved.is_empty() {
            Err(Error::Invalid(host_definition::RETIRED_SETUP))
        } else {
            Ok(saved)
        };
    }
    if let Some(host) = integrations::host_definition::project_host(root) {
        return Ok(vec![host.id.into()]);
    }
    if let Some(agent) = connected.filter(|id| crate::agents::find(id).is_some()) {
        return Ok(vec![agent.into()]);
    }
    let installed = crate::agents::detection::installed();
    choose_detected(&installed)
}

pub(in crate::review) const NO_AGENT: &str = "No agent detected. Choose an agent with --agent in a terminal or pass agents to the setup tool.";

fn choose_detected(installed: &[&str]) -> Result<Vec<String>, Error> {
    match installed {
        [agent] => Ok(vec![(*agent).into()]),
        [] => Err(Error::Invalid(NO_AGENT)),
        agents => Err(Error::Ambiguous {
            reason: "several agents detected; choose a target with --agent for shield setup or agents for the setup tool",
            alternatives: agents.iter().map(|id| (*id).into()).collect(),
            total: agents.len(),
        }),
    }
}

/// An empty selection identifies a retired receipt with no supported saved route.
pub(in crate::review) fn saved_agents(
    root: &Path,
    metadata: &Value,
) -> Result<Option<Vec<String>>, Error> {
    let Some(registration) = integrations::registration(metadata)? else {
        return Ok(None);
    };
    if let Some(definition) = registration.definition.as_ref() {
        if definition.host() == &host_definition::HUB
            || (!cfg!(windows) && host_definition::project_host(root).is_some())
        {
            // Separately owned native plugins keep their registration. Review
            // only the publisher route, which can replace the retired receipt.
            return Ok(Some(vec![host_definition::HUB.id.into()]));
        }
        return Ok(Some(
            registration
                .agents
                .into_keys()
                .chain(registration.mcp_surfaces.into_keys())
                .collect(),
        ));
    }
    let saved: Vec<String> = registration
        .agents
        .into_keys()
        .chain(registration.mcp_surfaces.into_keys())
        .collect();
    Ok((!saved.is_empty()).then_some(saved))
}

pub(crate) fn receipt(root: &Path, mut status: Value, outcome: &str) -> Value {
    if status["pending_resolution"] == "cancel" {
        status["setup_status"] = json!("cancelled");
        status["next"] = Value::Null;
        status["summary"] = Value::Null;
        return status;
    }
    if status["setup_error"].is_string() {
        if status["pending_setup"].is_object() {
            status["next_action"] = json!(
                "Review the interrupted changes with mcp_setup and pending: review, or choose pending: cancel."
            );
        }
        return status;
    }
    let coverage = &status["coverage"];
    let host = &coverage["host_integration"]["agent"];
    let changed = outcome != "unchanged";
    let project = json!(root);
    let adoption = host == "hub"
        && status["handed_over"]
            .as_array()
            .is_some_and(|ids| !ids.is_empty())
        && matches!(
            status["state"].as_str(),
            Some("configured" | "publication_required")
        );
    let (summary, next_action, next) = if adoption {
        (
            Some("The existing Shield registrations need Hub ownership.".to_owned()),
            "Review adoption with hub setup --adopt --server shield.",
            project::project_action(
                &project,
                "hub",
                "setup",
                &json!({"project":project,"adopt":true,"servers":["shield"]}),
                &["setup", "--adopt", "--server", "shield"],
            ),
        )
    } else if status["next"].is_object()
        || matches!(
            status["state"].as_str(),
            Some(
                "blocked" | "attention" | "disabled" | "interrupted" | "mcp_only" | "unconfigured"
            )
        )
    {
        (
            status["summary"].as_str().map(str::to_owned),
            status["next_action"].as_str().unwrap_or_default(),
            status["next"].clone(),
        )
    } else if let Some((summary, guidance, next)) = project::hub_notice(&status, &project, false) {
        (Some(summary), guidance, next)
    } else if status["enforcement"] == "disabled" {
        (
            None,
            "Shield enforcement is disabled. Use enable to review turning it back on.",
            project::project_action(&project, "shield", "enable", &json!({}), &["enable"]),
        )
    } else if changed && host != "hub" && outcome != "rules_published" {
        (
            None,
            "Reload the affected agents to load Shield.",
            project::project_action(&project, "shield", "doctor", &json!({}), &["doctor"]),
        )
    } else {
        (None, "", Value::Null)
    };
    let mut receipt = json!({"setup_status":outcome,"project":project,"project_id":status["project_id"],"policy_revision":status["policy_revision"],"enforcement":status["enforcement"],"integration_state":status["integration_state"],"cache_location":status["cache_location"],"next_action":next_action,"next":next});
    if let Some(summary) = summary {
        receipt["summary"] = json!(summary);
    }
    receipt["state"] = if adoption {
        json!("publication_required")
    } else {
        status["state"].clone()
    };
    if status["policy_files"]["error"].is_string() {
        receipt["policy_files"] = status["policy_files"].clone();
    }
    receipt
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cancellation_retains_preserved_files_and_skips_publication() {
        let receipt = receipt(
            Path::new("/srv/acme"),
            json!({
                "pending_resolution":"cancel", "preserved_paths":[".mcp.json"],
                "next":{"server":"hub"}, "next_action":"Preserved files are unverified."
            }),
            "resumed",
        );
        assert_eq!(receipt["setup_status"], "cancelled");
        assert!(receipt["next"].is_null());
        assert_eq!(receipt["preserved_paths"], json!([".mcp.json"]));
    }

    #[test]
    fn changed_native_setup_receipt_includes_project_bound_doctor_command() {
        let root = Path::new("/srv/acme project");
        let result = receipt(root, json!({"enforcement":"enabled"}), "configured");
        assert_eq!(
            result["next"],
            json!({"server":"shield","tool":"doctor","project":root,"arguments":{},
                "command":"shield","argv":["--project",root,"doctor"]})
        );
    }

    #[test]
    fn setup_infers_one_detected_agent_and_refuses_ambiguous_or_missing_targets() {
        assert_eq!(choose_detected(&["codex"]).unwrap(), ["codex"]);
        assert!(
            matches!(choose_detected(&["claude", "codex"]), Err(Error::Ambiguous { alternatives, total: 2, .. }) if alternatives == ["claude", "codex"])
        );
        assert!(matches!(choose_detected(&[]), Err(Error::Invalid(_))));
    }
}
