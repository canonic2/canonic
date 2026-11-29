//! Admit canonical JSON reuse only after the installed plugin preserves literals.

use super::{Command, Error, Plan, Result, Value, process, storage};
use std::{path::Path, time::Duration};

pub(super) fn verify(
    plan: &Plan,
    command: &Command,
    directory: &Path,
    cancelled: &impl Fn() -> bool,
) -> Result<()> {
    let temporary = tempfile::Builder::new()
        .prefix("literal-probe-")
        .tempdir_in(directory)?;
    let directory = temporary.path();
    let yaml = directory.join("dollar-probe.yaml");
    let json = directory.join("dollar-probe.json");
    let literal = "hub$$literal $${HUB_DOLLAR_PROBE_UNSET}";
    storage::atomic(&yaml, format!("services:\n  probe:\n    image: scratch\n    environment:\n      HUB_LITERAL: '{literal}'\n").as_bytes())?;
    let config = |file: &Path| -> Result<Value> {
        let output = process::run(
            command,
            &plan.endpoint,
            &[
                "compose",
                "--project-name",
                &plan.project,
                "--project-directory",
                plan.directory
                    .to_str()
                    .ok_or_else(|| Error::new("compose_path", "project path must be UTF-8"))?,
                "--env-file",
                "/dev/null",
                "-f",
                file.to_str()
                    .ok_or_else(|| Error::new("compose_path", "probe path must be UTF-8"))?,
                "config",
                "--format",
                "json",
            ],
            Duration::from_secs(10),
            cancelled,
        )?;
        serde_json::from_slice(&output)
            .map_err(|_| Error::new("compose_output", "literal probe returned invalid JSON"))
    };
    let first = config(&yaml)?;
    if first["services"]["probe"]["environment"]["HUB_LITERAL"] != literal {
        return Err(Error::new(
            "compose_literals",
            "installed Compose does not preserve literal dollars in canonical JSON",
        ));
    }
    storage::atomic(
        &json,
        &serde_json::to_vec(&first)
            .map_err(|_| Error::new("compose_output", "literal probe cannot be encoded"))?,
    )?;
    let second = config(&json)?;
    if second["services"]["probe"]["environment"]["HUB_LITERAL"] != literal {
        return Err(Error::new(
            "compose_literals",
            "installed Compose changes literal dollars when replaying canonical JSON",
        ));
    }
    Ok(())
}
