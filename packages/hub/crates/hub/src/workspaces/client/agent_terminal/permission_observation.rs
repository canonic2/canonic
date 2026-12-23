//! The launch selection is live owner data, for an interactive terminal and
//! for a foreground turn alike.

use super::{Duration, Path, Value, json, observe_at};

pub(super) const TIMEOUT: Duration = Duration::from_millis(200);

/// Copies the owner's answer into `report`; true when the terminal is closed.
/// The owner listens before its execution is admitted, so a missing endpoint
/// also means that the terminal closed.
pub(super) fn read(path: &Path, timeout: Duration, report: &mut Value) -> bool {
    let observed = match observe_at(path, &json!({"permission_mode": true}), timeout) {
        Ok(observed) => observed,
        Err(error) => return error.code == "terminal_missing",
    };
    if report["turn_observable"] == true
        && let Some(screen) = observed["screen"].as_str()
    {
        report["turn_state"] = json!(screen);
        if let Some(reason) = observed["reason"].as_str() {
            report["turn_state_reason"] = json!(reason);
        }
    }
    for field in [
        "permission_mode",
        "permission_mode_reason",
        "permission_mode_detail",
        "lifetime",
        "lifetime_state",
        "lifetime_reason",
    ] {
        if let Some(value) = observed.get(field) {
            report[field] = value.clone();
        }
    }
    observed["closed"] == true
}
