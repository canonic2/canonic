//! App launch, restart and observed readiness: stage records and readiness rules.
//!
//! Restart is terminate then launch. Each stage is recorded as it finishes, and
//! a failure reports the stages that completed; nothing here repeats a stage.
//! Readiness is an observed condition (the app's window in the foreground and,
//! optionally, a matching accessibility element), never process creation.
use crate::error::{Error, Result};
pub(crate) use canonic_driver_kit::lifecycle::{
    Observed, Readiness, Stages, launch_arguments, poll, wait,
};
use serde_json::{Value, json};

mod android;
mod device;
mod simulator;
mod termination;
pub(crate) use android::perform as android;
pub(crate) use device::perform as device;
pub(crate) use simulator::perform as simulator;

/// Checks launch and restart arguments before any receipt or platform command.
pub(crate) fn validate(args: &Value) -> Result<()> {
    bundle(args)?;
    launch_arguments(args)?;
    launch_environment(args)?;
    Readiness::parse(args)?;
    Ok(())
}

/// Per-process launch values, never applied to device-wide settings.
pub(crate) fn launch_environment(
    args: &Value,
) -> Result<std::collections::BTreeMap<String, String>> {
    let values: std::collections::BTreeMap<String, String> =
        serde_json::from_value(args.get("env").cloned().unwrap_or(json!({})))
            .map_err(|_| Error::invalid("env must map names to strings"))?;
    if values.len() > 128 {
        return Err(Error::invalid("At most 128 launch environment entries"));
    }
    for (key, value) in &values {
        if !crate::configuration::variable(key) {
            return Err(Error::invalid("Invalid launch environment name"));
        }
        crate::configuration::literal(value)?;
    }
    Ok(values)
}

/// Validates a reverse-DNS app identifier shared by simulator commands.
pub(crate) fn bundle(args: &Value) -> Result<&str> {
    let bundle = args
        .get("appId")
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty() && value.len() <= 256)
        .ok_or_else(|| Error::invalid("Required appId is missing"))?;
    if !bundle
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
    {
        return Err(Error::invalid("Invalid appId"));
    }
    Ok(bundle)
}

#[cfg(test)]
mod tests;
