//! Diagnostics for admission refusals: execution capacity holders and service
//! reuse conflicts, using the same frozen inputs as admission.

use super::{
    Error, Path, Plan, Registry, TargetPlans, compose, fingerprint_inputs, json, project, recreate,
};
use crate::features::configuration::graph::TargetKind;
use std::fmt::Write as _;

/// Names each execution holding a slot in an `execution_capacity` refusal,
/// with its workspace name and the commands that end it. Other errors pass
/// through unchanged.
pub(super) fn capacity(mut error: Error, state: &Registry, root: &Path) -> Error {
    if error.code != "execution_capacity" {
        return error;
    }
    let Some(serde_json::Value::Array(holders)) = error.context.get_mut("executions") else {
        return error;
    };
    let stop = project::command(root, "process stop --execution");
    let attach = project::command(root, "agent attach");
    // MCP calls resolve their own project, so a stop route without `project`
    // would select the server's project instead of the refusing one.
    let project_root = project::root_of(root);
    let mut listed = Vec::with_capacity(holders.len());
    for holder in holders.iter_mut() {
        let id = holder["execution_id"]
            .as_str()
            .unwrap_or_default()
            .to_owned();
        let kind = holder["kind"].as_str().unwrap_or_default().to_owned();
        let workspace = state
            .workspaces
            .get(holder["workspace_id"].as_str().unwrap_or_default())
            .map(|workspace| workspace.name.as_str());
        listed.push(format!(
            "{id} ({}, {kind})",
            workspace.unwrap_or("unknown workspace")
        ));
        holder["workspace"] = json!(workspace);
        holder["stop_command"] = format!("{stop} {id}").into();
        holder["stop_tool"] =
            json!({"tool":"process_stop","arguments":{"project":project_root,"execution":id}});
        if kind == "shell" {
            holder["attach_command"] = format!("{attach} {id}").into();
        }
    }
    write!(
        error.message,
        ": {}. End one you started, or one the user approves, then retry: `{stop} ID` \
         (MCP: process_stop with `project` {} and `execution` ID, as in each holder's \
         `stop_tool`). For an agent terminal (kind shell) whose \
         MCP connection is still open, the user can instead run `{attach} ID` in a terminal and exit \
         the agent. A stopping execution frees its slot when cleanup finishes.",
        listed.join(", "),
        project_root.display(),
    )
    .expect("writing to a string");
    error
}

pub(super) fn describe(
    mut error: Error,
    state: &Registry,
    planned: &TargetPlans,
    root: &Path,
    file: Option<&Path>,
) -> Error {
    if error.code == "execution_capacity" {
        return capacity(error, state, root);
    }
    if error.code != "service_conflict" {
        return error;
    }
    if error.context["reason"] == "inputs_changed" {
        describe_input_changes(&mut error, state, planned, root, file);
        return error;
    }
    let generation = error.context["blocking_generation_id"]
        .as_str()
        .expect("blocking generation");
    let command = project::command(root, &format!("operation show {generation}"));
    let next = json!({"command":command,"tool":"operation_show","arguments":{"project":project::root_of(root),"id":generation}});
    let guidance = if error.context["reason"] == "manager_changed" {
        let run = &state.runs[generation];
        let (code, guidance) = if run.has_cleanup_blocker() {
            (
                "recovery_required",
                "Clear the reported cleanup blocker. Hub retries cleanup automatically.",
            )
        } else {
            (
                "process_cleanup_pending",
                "Hub is settling the previous generation. Retry after cleanup completes.",
            )
        };
        error.code = code.into();
        error
            .context
            .insert("cleanup_errors".into(), json!(run.cleanup_errors));
        guidance
    } else {
        match error.context["blocking_phase"].as_str() {
            Some("degraded") => "Retry after readiness recovers.",
            Some("stopping") => "Retry after cleanup completes.",
            _ => "Resolve the generation's reported failure or cleanup before retrying.",
        }
    };
    write!(
        error.message,
        " Inspect the blocking generation with `{command}`. {guidance}"
    )
    .expect("writing to a string");
    error.context.insert("next".into(), next);
    error
}

fn describe_input_changes(
    error: &mut Error,
    state: &Registry,
    planned: &TargetPlans,
    root: &Path,
    file: Option<&Path>,
) {
    let generation = error.context["generation_id"].as_str().expect("generation");
    let target = error.context["target"].as_str().expect("target").to_owned();
    let incoming = planned
        .generations
        .get(&target)
        .and_then(|id| planned.plans.get(id));
    let plans = state.node_plans.get(generation).zip(incoming);
    let mut member_settings = false;
    if let Some((current, incoming)) = plans {
        let members = state.runs.get(generation).and_then(|run| {
            compose::Members::recreated(&run.plan_path.with_file_name(&target))
                .ok()
                .flatten()
        });
        let mut changed = unapplied_inputs(current, incoming, members.as_ref());
        member_settings = changed.contains(&COMPOSE_MODEL);
        let dependencies = &state.executions.instances[generation].dependencies;
        if dependencies
            .keys()
            .filter_map(|id| state.executions.instances.get(id))
            .any(|dependency| {
                planned
                    .fingerprints
                    .get(&dependency.target)
                    .is_some_and(|fingerprint| *fingerprint != dependency.fingerprint)
            })
        {
            changed.push("dependency inputs");
        }
        if !changed.is_empty() {
            write!(
                error.message,
                " Changed inputs include {} (values redacted).",
                changed.join(", ")
            )
            .expect("writing to a string");
            error
                .context
                .insert("changed_inputs".into(), json!(changed));
        }
    }
    error.message.push_str(" Restore matching inputs and retry, or replace the service by stopping its owning executions and starting the intended targets.");
    let compose_replacement = plans.is_some_and(|(current, incoming)| {
        [current.as_ref(), incoming].iter().all(|plan| {
            plan.services
                .values()
                .any(|service| service.compose.is_some())
        })
    });
    if compose_replacement
        && let Some(owner) = error.context["owners"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|owner| state.executions.executions.get(owner.as_str()?))
            .find(|execution| {
                execution
                    .roots
                    .values()
                    .all(|id| state.executions.instances[id].kind == TargetKind::Service)
            })
    {
        let mut command = format!("doctor --execution {}", owner.id);
        let mut arguments = json!({"project":project::root_of(root),"execution":owner.id});
        if let Some(file) = file {
            write!(
                command,
                " --config {}",
                crate::interface::output::shell_quote(&file.to_string_lossy())
            )
            .expect("writing to a string");
            arguments["config"] = json!(file);
        }
        let command = project::command(root, &command);
        write!(
            error.message,
            " Check the Compose replacement first with `{command}`."
        )
        .expect("writing to a string");
        if member_settings {
            let recreate = project::command(
                root,
                &format!(
                    "process recreate --execution {} --target {} --service NAME",
                    owner.id,
                    crate::interface::output::shell_quote(&target)
                ),
            );
            write!(
                error.message,
                " If only one member's settings changed, `{recreate}` applies them while the other members keep running."
            )
            .expect("writing to a string");
        }
        error.context.insert(
            "next".into(),
            json!({"command":command,"tool":"doctor","arguments":arguments}),
        );
    }
}

/// Labels that member recreation also uses to tell what it already compared.
pub(super) const ENVIRONMENT: &str = "environment";
pub(super) const COMPOSE_MODEL: &str = "resolved Compose model";
pub(super) const COMPOSE_INPUTS: &str = "Compose source inputs or retained volumes";
pub(super) const SECRETS: &str = "launch-time secrets";

/// Labels of what `incoming` changes in the live group, leaving out the settings
/// its recreated `members` already have.
pub(super) fn unapplied_inputs(
    current: &Plan,
    incoming: &Plan,
    members: Option<&compose::Members>,
) -> Vec<&'static str> {
    let mut changed = changed_inputs(current, incoming);
    let Some(members) = members else {
        return changed;
    };
    if recreate::applied(members, incoming).unwrap_or(false) {
        changed.retain(|label| *label == SECRETS);
    } else if changed.is_empty() {
        changed.push("recreated Compose members");
    }
    changed
}

pub(super) fn changed_inputs(current: &Plan, incoming: &Plan) -> Vec<&'static str> {
    let (Ok((current, current_ports, _)), Ok((incoming, incoming_ports, _))) =
        (fingerprint_inputs(current), fingerprint_inputs(incoming))
    else {
        return Vec::new();
    };
    // Compare private values in memory. Only fixed field labels leave this function.
    let mut changed: Vec<_> = [
        (ENVIRONMENT, &["/command/environment"][..]),
        (
            "command or arguments",
            &["/command/arguments", "/command/program"],
        ),
        (
            "executable or working directory",
            &["/command/executable", "/command/cwd"],
        ),
        ("sandbox policy", &["/command/sandbox", "/hook_sandbox"]),
        (
            "readiness probe inputs",
            &[
                "/probe",
                "/deadline_ms",
                "/compose/require_health",
                "/compose/member_health",
                "/compose/selected_health",
                "/compose/startup_timeout_ms",
            ],
        ),
        (
            "Docker engine or context",
            &[
                "/compose/engine",
                "/compose/endpoint",
                "/compose/context",
                "/docker_listener",
            ],
        ),
        (COMPOSE_MODEL, &["/compose/model"]),
        (
            COMPOSE_INPUTS,
            &[
                "/compose/inputs",
                "/compose/deferred",
                "/compose/snapshot_digests",
                "/compose/volumes",
            ],
        ),
        (SECRETS, &["/process_secrets"]),
        ("hooks", &["/hooks"]),
        ("dependency conditions", &["/dependencies"]),
        ("routes", &["/route", "/routes"]),
    ]
    .into_iter()
    .filter_map(|(label, fields)| {
        fields
            .iter()
            .any(|field| current.pointer(field) != incoming.pointer(field))
            .then_some(label)
    })
    .collect();
    if current_ports != incoming_ports || current["ports"] != incoming["ports"] {
        changed.push("port bindings");
    }
    if changed.is_empty() && current != incoming {
        changed.push("other service settings");
    }
    changed
}
