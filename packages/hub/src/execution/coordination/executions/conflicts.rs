//! Diagnostics for service reuse refusals, using the same frozen inputs as admission.

use super::{Error, Path, Plan, Registry, TargetPlans, fingerprint_inputs, json, project};
use crate::features::configuration::graph::TargetKind;
use std::fmt::Write as _;

pub(super) fn describe(
    mut error: Error,
    state: &Registry,
    planned: &TargetPlans,
    root: &Path,
    file: Option<&Path>,
) -> Error {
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
    let target = error.context["target"].as_str().expect("target");
    let incoming = planned
        .generations
        .get(target)
        .and_then(|id| planned.plans.get(id));
    let plans = state.node_plans.get(generation).zip(incoming);
    if let Some((current, incoming)) = plans {
        let mut changed = changed_inputs(current, incoming);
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
        error.context.insert(
            "next".into(),
            json!({"command":command,"tool":"doctor","arguments":arguments}),
        );
    }
}

fn changed_inputs(current: &Plan, incoming: &Plan) -> Vec<&'static str> {
    let (Ok((current, current_ports, _)), Ok((incoming, incoming_ports, _))) =
        (fingerprint_inputs(current), fingerprint_inputs(incoming))
    else {
        return Vec::new();
    };
    // Compare private values in memory. Only fixed field labels leave this function.
    let mut changed: Vec<_> = [
        ("environment", &["/command/environment"][..]),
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
        ("resolved Compose model", &["/compose/model"]),
        (
            "Compose source inputs or retained volumes",
            &[
                "/compose/inputs",
                "/compose/snapshot_digests",
                "/compose/volumes",
            ],
        ),
        ("launch-time secrets", &["/process_secrets"]),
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
