//! A personal CLI preference, offered separately after project registration.
//! Never store the user's settings or their contents in a project receipt.

use super::{Error, Terminal, review};
use crate::review::integrations::agy_startup::{hooks_installed, preference, settings_path};
use canonic_agent_kit::storage;
use serde_json::Value;
use std::path::Path;

mod prompt;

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
    let Some(path) = settings_path(root) else {
        return;
    };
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

/// Gate on Antigravity's own installed hooks and enabled enforcement rather
/// than overall `state == "configured"`, so unrelated warnings on other agents
/// or rules do not suppress offering the startup preference.
fn installed(status: &Value) -> bool {
    status["enforcement"] == "enabled"
        && status["policy_files"]["error"].is_null()
        && status["coverage"]["installed_integrations"]
            .as_array()
            .map(Vec::as_slice)
            .is_some_and(hooks_installed)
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

#[cfg(test)]
mod tests;
