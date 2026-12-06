//! Docker context endpoint discovery and the read-only engine probe.

use super::{Command, Error, Result, Value};
use serde_json::json;
use std::time::Duration;

/// Read-only engine checks for one context, using the startup budgets and rules.
pub(crate) fn probe(command: &Command, context: &str) -> Value {
    let never = || false;
    let endpoint = match endpoint(command, context, &never) {
        Ok(endpoint) => endpoint,
        Err(error) => return json!({"context":context,"ok":false,"error":error.code}),
    };
    let version = super::process::run(
        command,
        &endpoint,
        &["compose", "version", "--short"],
        Duration::from_secs(10),
        &never,
    )
    .ok()
    .and_then(|bytes| String::from_utf8(bytes).ok())
    .map(|text| text.trim().trim_start_matches('v').to_owned());
    let info = super::process::run(
        command,
        &endpoint,
        &["info", "--format", "{{json .OSType}}"],
        Duration::from_secs(10),
        &never,
    )
    .ok()
    .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok());
    let available = version.as_deref().is_some_and(|text| !text.is_empty());
    let linux = info.as_ref().and_then(Value::as_str) == Some("linux");
    json!({
        "context": context,
        "endpoint_kind": "unix",
        "compose_version": version,
        "compose_available": available,
        "engine_reachable": info.is_some(),
        "linux_containers": linux,
        "ok": available && linux,
    })
}

pub(super) fn endpoint(
    command: &Command,
    context: &str,
    cancelled: &impl Fn() -> bool,
) -> Result<String> {
    endpoint_for_admission(command, context, cancelled, false)
}

pub(super) fn endpoint_for_admission(
    command: &Command,
    context: &str,
    cancelled: &impl Fn() -> bool,
    show_private: bool,
) -> Result<String> {
    let contexts: Value = serde_json::from_slice(&super::process::run_for_admission(
        command,
        "",
        &["context", "inspect", context],
        Duration::from_secs(10),
        cancelled,
        show_private,
    )?)
    .map_err(|_| Error::new("compose_context", "invalid Docker context inspection"))?;
    contexts[0]["Endpoints"]["docker"]["Host"]
        .as_str()
        .filter(|s| s.starts_with("unix:///"))
        .map(str::to_owned)
        .ok_or_else(|| {
            Error::new(
                "compose_context",
                "Compose requires a local Unix-socket Docker endpoint",
            )
        })
}
