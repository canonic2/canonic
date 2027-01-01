//! Admission and pacing for Testrun mobile action batches.
use crate::error::{Error, Result};
use serde_json::{Value, json};

pub const MAX_STEPS: usize = 8;
/// Fields each `act` action accepts besides `action`.
#[must_use]
pub fn action_fields(action: &str) -> Option<&'static [&'static str]> {
    Some(match action {
        "tap" => &["point", "element", "allowPartial"],
        "swipe" => &["from", "to", "durationMs"],
        "long_press" => &["point", "durationMs", "element", "allowPartial"],
        "key" => &["key", "modifiers"],
        "type_text" => &["text", "replace", "element"],
        "app_launch" | "app_restart" => &["appId", "readiness", "args", "env"],
        "app_terminate" => &["appId"],
        "open_url" => &["url"],
        "delay" => &["durationMs"],
        _ => return None,
    })
}

/// Check an action without adding session authority.
/// # Errors
/// Reject unknown fields or mixed targets.
pub fn prepare(index: usize, action: &Value) -> Result<Value> {
    let operation = action["action"]
        .as_str()
        .ok_or_else(|| Error::invalid("Choose an action"))?;
    let allowed = action_fields(operation).ok_or_else(|| Error::invalid("Unsupported action"))?;
    let mut input = action
        .as_object()
        .cloned()
        .ok_or_else(|| Error::invalid("An action must be an object"))?;
    if let Some(key) = input
        .keys()
        .find(|key| *key != "action" && !allowed.contains(&key.as_str()))
    {
        let mut error = Error::invalid(format!(
            "actions[{index}] ({operation}).{key} is not a supported field; allowed fields: action, {}",
            allowed.join(", ")
        ));
        if matches!(operation, "tap" | "long_press") && matches!(key.as_str(), "x" | "y") {
            error=error.details(json!({"example":{"action":operation,"point":{"x":0.5,"y":0.5}},"coordinateSource":"Use the observed target position; example coordinates are illustrative"}));
        }
        return Err(error);
    }
    input.remove("action");
    if matches!(operation, "swipe" | "long_press") && !input.contains_key("durationMs") {
        input.insert(
            "durationMs".into(),
            json!(if operation == "swipe" { 150 } else { 500 }),
        );
    }

    let input = Value::Object(input);
    canonic_driver_kit::batch::validate_target(operation, &input)?;
    canonic_driver_kit::batch::validate_duration(operation, &input).map_err(|mut error| {
        error.message = format!("actions[{index}] ({operation}).{}", error.message);
        error
    })?;
    Ok(input)
}

/// Default batch deadline from admission; managed act batches use it.
pub const BATCH_TIMEOUT_MS: u64 = 120_000;
/// Most time one call may spend in requested delays and gestures, leaving the
/// rest of the deadline for dispatch, settling and screenshots.
const DURATION_BUDGET_MS: u64 = 90_000;

/// A delay holds time between steps and sends nothing to the device.
#[must_use]
pub fn delay_step(name: &str) -> bool {
    name == "delay"
}

/// # Errors
/// Refuses a call whose delays and gesture durations exceed 90 s or `timeout_ms`,
/// naming the step that crosses the limit.
pub fn duration_budget<'a>(
    steps: impl IntoIterator<Item = (&'a str, &'a Value)>,
    timeout_ms: u64,
) -> Result<()> {
    let limit = DURATION_BUDGET_MS.min(timeout_ms);
    let mut total = 0_u64;
    for (index, (name, arguments)) in steps.into_iter().enumerate() {
        if !matches!(name, "delay" | "swipe" | "long_press") {
            continue;
        }
        total = total.saturating_add(arguments["durationMs"].as_u64().unwrap_or(0));
        if total > limit {
            return Err(Error::invalid(format!(
                "Delays and gesture durations total {total} ms, over the {limit} ms limit for one call; continue in another call"
            ))
            .at_action(index, Some(name)));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mobile_gesture_defaults_and_preflight() {
        let point = json!({"x":0.5,"y":0.25});
        let press = json!({"action":"long_press","point":point});
        assert_eq!(prepare(0, &press).unwrap()["durationMs"], 500);
        for invalid in [
            json!({"action":"tap","point":{"x":1.1,"y":0}}),
            json!({"action":"swipe","from":point}),
        ] {
            assert!(prepare(0, &invalid).is_err());
        }
    }

    #[test]
    fn gesture_errors_identify_the_batch_field_and_received_duration() {
        let point = json!({"x":0.5,"y":0.25});
        for action in [
            json!({"action":"swipe","from":point,"to":point,"durationMs":10001}),
            json!({"action":"long_press","point":point,"durationMs":10001}),
        ] {
            let name = action["action"].as_str().unwrap();
            let error = prepare(2, &action).unwrap_err();
            assert_eq!(error.code, "INVALID_ARGUMENT");
            assert_eq!(
                error.message,
                format!(
                    "actions[2] ({name}).durationMs must be between 0 and 10000; received 10001"
                )
            );
        }
    }
}
