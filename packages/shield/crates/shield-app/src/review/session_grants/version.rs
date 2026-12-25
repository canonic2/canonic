//! Temporary policy when hooks already run a newer Shield than this server.
//!
//! A batch is bound to the reviewed policy as one Shield version reads it, so
//! hooks never apply a batch that another version prepared.
use super::{Context, Record, Value, json};
use crate::review::project::{RECONNECT, newer_shield, newer_shield_summary};

const NOT_APPLIED: &str = "The installed Shield's hooks don't apply temporary policy prepared in this session, even when it is saved as active.";

/// Name both versions in a result, and the reconnect as its next step while
/// the batch could still be approved or used.
pub(super) fn annotate(context: &Context, row: &Record, mut value: Value) -> Value {
    let Some(installed) = context
        .newer_shield
        .as_deref()
        .filter(|_| row.policy.is_some())
    else {
        return value;
    };
    let versions = newer_shield(installed);
    let status = value["grant_status"]
        .as_str()
        .or(value["proposal_status"].as_str());
    if matches!(
        status,
        Some("pending" | "active" | "suspended" | "unavailable" | "stale")
    ) {
        value["next_action"] = json!(format!(
            "{} {NOT_APPLIED} {RECONNECT} If the access is still needed then, call session_grant_propose for a fresh review before proposing a saved policy change.",
            newer_shield_summary(&versions)
        ));
    }
    value["newer_shield"] = versions;
    value
}

/// The approval form, opening with the mismatch. The batch itself already
/// fits the form limit, so this short notice never hides or refuses it.
pub(super) fn form(context: &Context, row: &Record, message: String) -> String {
    match &context.newer_shield {
        Some(installed) if row.policy.is_some() => format!(
            "{} {NOT_APPLIED} Cancel, reconnect the Shield MCP server or restart the agent session, then ask for this again.\n\n{message}",
            newer_shield_summary(&newer_shield(installed))
        ),
        _ => message,
    }
}
