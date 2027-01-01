//! Bounded mobile audio capture and probe measurement.
pub mod probe;

use serde_json::{Value, json};

/// Add the target identity and observation time to a playback result.
pub fn stamp(value: &mut Value, target: &crate::targets::Target) {
    value["targetId"] = json!(target.identity.target_id);
    value["generation"] = json!(target.identity.generation);
    value["observedAt"] = json!(probe::utc());
    value["audibility"] = json!("unverified");
}
