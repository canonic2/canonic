//! Pure managed-action validation and translation to admitted batch steps.
use crate::error::{Error, Result};
use serde_json::{Value, json};

pub(crate) fn steps(args: &Value) -> Result<Value> {
    let definitions = crate::catalog::internal_tools();
    let actions = args["actions"]
        .as_array()
        .filter(|a| !a.is_empty() && a.len() <= canonic_driver_kit::batch::MAX_STEPS)
        .ok_or_else(|| Error::invalid("Supply 1..8 actions"))?;
    let mut steps = Vec::new();
    for (index, action) in actions.iter().enumerate() {
        steps.push(
            step(index, action, &definitions)
                .map_err(|error| error.at_action(index, action["action"].as_str()))?,
        );
    }
    crate::qa::duration_budget(
        steps
            .iter()
            .map(|s| (s["tool"].as_str().unwrap_or(""), &s["arguments"])),
        crate::qa::BATCH_TIMEOUT_MS,
    )?;
    Ok(json!(steps))
}

fn step(index: usize, action: &Value, definitions: &[Value]) -> Result<Value> {
    let operation = action["action"]
        .as_str()
        .ok_or_else(|| Error::invalid("Choose an action"))?;
    let input = canonic_driver_kit::batch::prepare(index, action).map_err(|error| {
        if crate::catalog::action_fields(operation).is_some() { return error; }
        if crate::browser::api::browser_action(operation) {
            return Error::invalid(format!(
                "{operation} is a browser action; pass the browser: targetId from connect, or use browser_send"
            ));
        }
        Error::invalid(
            "Unsupported action; choose tap, swipe, long_press, key, type_text, app_launch, app_terminate, app_restart, open_url or delay",
        )
    })?;
    // Validate caller arguments before creating any mutation receipt. The
    // retained owner supplies only authority, scope and display references.
    let mut schema = if operation == "delay" {
        crate::catalog::delay_schema()
    } else {
        definitions
            .iter()
            .find(|tool| tool["name"] == operation)
            .unwrap()["inputSchema"]
            .clone()
    };
    if let Some(required) = schema["required"].as_array_mut() {
        required.retain(|field| {
            !matches!(
                field.as_str(),
                Some(
                    "runId"
                        | "goalId"
                        | "sessionId"
                        | "leaseId"
                        | "commandId"
                        | "scope"
                        | "display"
                )
            )
        });
    }
    crate::schema::validate_at(&schema, &input, &format!("actions[{index}] ({operation})"))
        .map_err(|mut error| {
            if operation == "delay"
                && action["durationMs"].as_u64() > Some(crate::catalog::DELAY_MAX_MS)
            {
                error
                    .message
                    .push_str("; split a longer wait across several delays");
            }
            error
        })?;
    Ok(json!({"tool":operation,"arguments":input}))
}

/// `android_chords` is the selected controller's recorded keycombination probe.
pub(super) fn backend_options(
    steps: &Value,
    kind: &str,
    control_path: Option<&str>,
    android_chords: bool,
) -> Result<()> {
    for (index, step) in steps.as_array().into_iter().flatten().enumerate() {
        let name = step["tool"].as_str().unwrap_or("");
        if crate::qa::delay_step(name) {
            continue;
        }
        if kind == "android" {
            crate::mobile::validate_android(name, &step["arguments"], android_chords)
        } else {
            crate::mobile::validate_backend_options(kind, control_path, name, &step["arguments"])
        }
        .map_err(|error| error.at_action(index, Some(name)))?;
    }
    Ok(())
}
