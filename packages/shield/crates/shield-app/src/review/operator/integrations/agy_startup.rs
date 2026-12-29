//! A personal CLI preference, offered separately after project registration.
//! Never store the user's settings or their contents in a project receipt.

use super::{Error, Terminal, review};
use canonic_agent_kit::storage;
use serde_json::{Value, value::RawValue};
use std::{collections::BTreeMap, path::Path};

mod prompt;

const SETTINGS: &str = ".gemini/antigravity-cli/settings.json";
const INVALID: &str =
    "Check the format of ~/.gemini/antigravity-cli/settings.json before retrying.";

/// The project transaction is already complete. A declined or failed personal
/// change must not restart it or put a home file in its recovery plan.
pub(in crate::review::operator) fn offer(root: &Path, agents: &[String]) {
    if !agents.is_empty() && !agents.iter().any(|a| matches!(a.as_str(), "agy" | "hub")) {
        return;
    }
    if !root.join(".agents/hooks.json").is_file() {
        return;
    }
    let Some(mut tty) = Terminal::open() else {
        return;
    };
    let Ok(status) = review::open_diagnostics(root).and_then(|ctx| review::project::status(&ctx))
    else {
        return;
    };
    if !installed(&status) {
        return;
    }
    let Some(home) = std::env::home_dir().filter(|p| p.is_absolute() && p.is_dir()) else {
        return;
    };
    let path = home.join(SETTINGS);
    if path.starts_with(root) {
        return;
    }
    let result = configure(&path, || {
        tty.setup_review(prompt::REVIEW)?;
        tty.choose(
            prompt::TITLE,
            prompt::CONTEXT,
            prompt::OPTIONS,
            prompt::DEFAULT,
        )
        .map(|answer| answer == "save")
    });
    match result {
        Ok(true) => {
            let _ = tty.note(
                "Antigravity CLI startup saved",
                "Start agy normally. To change these defaults, open /config in agy.",
            );
        }
        Ok(false) | Err(Error::Cancelled) => {}
        Err(error) => {
            let _ = tty.note(
                "Project setup complete. Check Antigravity CLI startup separately.",
                &error.to_string(),
            );
        }
    }
}

fn installed(status: &Value) -> bool {
    status["state"] == "configured"
        && status["enforcement"] == "enabled"
        && status["coverage"]["installed_integrations"]
            .as_array()
            .is_some_and(|rows| {
                rows.iter().any(|row| {
                    row["agent"] == "agy"
                        && row["surface"] == "native-hooks"
                        && row["status"] == "installed"
                })
            })
}

fn configure(path: &Path, confirm: impl FnOnce() -> Result<bool, Error>) -> Result<bool, Error> {
    let before = storage::read(path).map_err(|_| {
        Error::Invalid("Cannot safely read ~/.gemini/antigravity-cli/settings.json.")
    })?;
    let Some(after) = preference(before.as_deref().unwrap_or("{}"))? else {
        return Ok(false);
    };
    if !confirm()? {
        return Ok(false);
    }
    storage::write(path, &after, true, before.as_deref()).map_err(|_| {
        Error::Invalid("Could not save the reviewed Antigravity settings. Check for concurrent edits and retry setup.")
    })?;
    Ok(true)
}

fn preference(source: &str) -> Result<Option<String>, Error> {
    let invalid = || Error::Invalid(INVALID);
    let Value::Object(settings) = crate::json::parse(source.as_bytes()).map_err(|_| invalid())?
    else {
        return Err(invalid());
    };
    for key in ["agentMode", "toolPermission", "enableTerminalSandbox"] {
        if settings
            .keys()
            .any(|k| k != key && k.eq_ignore_ascii_case(key))
        {
            return Err(invalid());
        }
    }
    // Preserve explicit review and planning choices. Never work around a
    // stricter tool setting or assume automatic command execution is safe.
    match settings.get("agentMode").map(Value::as_str) {
        None | Some(Some("auto" | "accept-edits")) => {}
        Some(Some("" | "plan")) => return Ok(None),
        _ => return Err(invalid()),
    }
    match settings.get("toolPermission").map(Value::as_str) {
        None | Some(Some("request-review")) => {}
        Some(Some("strict" | "proceed-in-sandbox" | "always-proceed")) => return Ok(None),
        _ => return Err(invalid()),
    }
    if settings
        .get("enableTerminalSandbox")
        .is_some_and(|v| !v.is_boolean())
    {
        return Err(invalid());
    }
    if settings.get("agentMode").and_then(Value::as_str) == Some("accept-edits")
        && settings.get("enableTerminalSandbox") == Some(&Value::Bool(true))
    {
        return Ok(None);
    }
    // Keep unrelated values verbatim, including numbers and nested permissions.
    let mut fields: BTreeMap<String, &RawValue> =
        serde_json::from_str(source).map_err(|_| invalid())?;
    fields.insert(
        "agentMode".into(),
        serde_json::from_str(r#""accept-edits""#).expect("mode"),
    );
    fields.insert(
        "enableTerminalSandbox".into(),
        serde_json::from_str("true").expect("sandbox"),
    );
    let mut output = serde_json::to_string_pretty(&fields).map_err(|_| invalid())?;
    output.push('\n');
    Ok(Some(output))
}

#[cfg(test)]
mod tests;
