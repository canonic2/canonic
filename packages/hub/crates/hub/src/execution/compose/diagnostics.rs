//! Best-effort private application-log snapshots before owned Compose cleanup.

use super::{Command, Plan, Report, Result, process, resources};
use std::{
    path::Path,
    time::{Duration, Instant},
};

/// Diagnostic failure never prevents cleanup or replaces its original cause.
pub(super) fn capture(
    plan: &Plan,
    command: &Command,
    report: &Report,
    directory: &Path,
) -> Result<()> {
    let Some(receipt) = &report.compose else {
        return Ok(());
    };
    if receipt.containers.is_empty() {
        return Ok(());
    }
    let deadline = Instant::now() + Duration::from_secs(10);
    plan.engine_with_timeout(command, deadline.saturating_duration_since(Instant::now()))?;
    let mut failures = Vec::new();
    let containers: Vec<_> = receipt.containers.values().collect();
    for objects in containers.chunks(resources::INSPECT_BATCH) {
        if Instant::now() >= deadline {
            failures.push("capture deadline exceeded; remaining containers omitted".into());
            break;
        }
        let states = match resources::diagnostic_containers(
            plan,
            command,
            objects,
            deadline.saturating_duration_since(Instant::now()),
        ) {
            Ok(states) => states,
            Err(error) => {
                failures.push(error.to_string());
                continue;
            }
        };
        for (object, state) in objects.iter().zip(states) {
            if Instant::now() >= deadline {
                failures.push("capture deadline exceeded; remaining containers omitted".into());
                break;
            }
            let header = format!(
                "container {}: {}",
                object.name,
                resources::state_summary(&state)
            );
            if let Some(checks) = state["Health"]["Log"].as_array() {
                let outcome = serde_json::to_vec(checks)
                    .map_err(|_| super::Error::new("compose_output", "cannot encode health output"))
                    .and_then(|bytes| {
                        super::verify_directory(directory)?;
                        process::append_snapshot(
                            &directory.join("stderr.log"),
                            &format!("container {} health checks", object.name),
                            &bytes,
                        )
                    });
                if !matches!(outcome, Ok(false)) {
                    failures.push(format!("{}: health-check output incomplete", object.name));
                }
            }
            let result = process::capture_logs(
                command,
                &plan.endpoint,
                &object.id,
                deadline.saturating_duration_since(Instant::now()),
                directory,
                &header,
            );
            if let Err(error) = result {
                failures.push(format!("{}: {}", object.name, error.code));
            }
        }
    }
    if failures.is_empty() {
        Ok(())
    } else {
        Err(super::Error::new(
            "compose_diagnostics",
            failures.join(", "),
        ))
    }
}
