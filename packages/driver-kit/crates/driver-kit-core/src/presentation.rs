//! Remove private controller identity from public result projections.
use serde_json::{Value, json};
#[must_use]
pub fn clean(mut value: Value) -> Value {
    match &mut value {
        Value::Object(object) => {
            if let Some(env) = object.get_mut("env").and_then(Value::as_object_mut) {
                for value in env.values_mut() {
                    *value = json!("<redacted>");
                }
            }
            for key in [
                "runId",
                "goalId",
                "sessionId",
                "leaseId",
                "requestedLeaseId",
                "leaseVersion",
                "session",
                "socket",
                "lockPath",
                "reportedOwnerPid",
                "pid",
                "ownerEpoch",
                "commandId",
                "cleanupRequestId",
            ] {
                object.remove(key);
            }
            for item in object.values_mut() {
                *item = clean(item.take());
            }
        }
        Value::Array(items) => {
            for item in items {
                *item = clean(item.take());
            }
        }
        _ => {}
    }
    value
}
