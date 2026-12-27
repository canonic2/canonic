//! Shared mobile input validation before dispatch to a platform.
use crate::ui::Point;
use canonic_driver_kit_core::error::{Error, Result};
use serde_json::{Value, json};

pub const MAX_STEPS: usize = 8;
pub const DELAY_MAX_MS: u64 = 60_000;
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

/// # Errors
/// Reject malformed URLs without restricting host-supported schemes.
pub fn url(url: &str) -> Result<&str> {
    let scheme = url.split_once(':').map_or("", |(scheme, _)| scheme);
    if url.len() > 4096
        || scheme.is_empty()
        || !scheme.starts_with(|c: char| c.is_ascii_alphabetic())
        || !scheme
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "+-.".contains(c))
        || url.chars().any(|c| c.is_control() || c.is_whitespace())
    {
        return Err(Error::invalid(
            "Invalid URL; supply a scheme and no whitespace, within 4096 bytes",
        ));
    }
    Ok(url)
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
    if matches!(operation, "tap" | "long_press") {
        crate::ui::semantic::validate_pointer(action)?;
    }
    if matches!(operation, "swipe" | "long_press") && !input.contains_key("durationMs") {
        input.insert(
            "durationMs".into(),
            json!(if operation == "swipe" { 150 } else { 500 }),
        );
    }

    Ok(Value::Object(input))
}

/// # Errors
/// Require a normalized point in the named argument.
pub fn point(args: &Value, key: &str) -> Result<[f64; 2]> {
    let point: Point = serde_json::from_value(
        args.get(key)
            .cloned()
            .ok_or_else(|| Error::invalid("A typed point is required"))?,
    )
    .map_err(|_| Error::invalid("Invalid normalized point"))?;
    point.validate()
}

/// # Errors
/// Reject out-of-bounds coordinates, invalid targets and unbounded gestures.
pub fn validate_input(name: &str, args: &Value) -> Result<()> {
    if matches!(name, "tap" | "long_press") {
        crate::ui::semantic::validate_pointer(args)?;
        if args.get("point").is_some() {
            point(args, "point")?;
        }
    }
    if name == "swipe" {
        point(args, "from")?;
        point(args, "to")?;
    }
    if matches!(name, "long_press" | "swipe") {
        let duration = args["durationMs"].as_u64().ok_or_else(|| {
            Error::invalid("durationMs must be an integer between 0 and 10000 ms")
        })?;
        crate::ui::validate_gesture_duration(duration)?;
    }
    Ok(())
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
