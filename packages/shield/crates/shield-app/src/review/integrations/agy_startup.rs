//! Personal Antigravity CLI startup preference inspection and update.
//! Never store the user's settings or their contents in a project receipt.

use crate::review::Error;
use canonic_agent_kit::storage;
use serde_json::{Value, value::RawValue};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

pub(in crate::review) const SETTINGS: &str = ".gemini/antigravity-cli/settings.json";
const INVALID: &str =
    "Check the format of ~/.gemini/antigravity-cli/settings.json before retrying.";
pub(in crate::review) const ADVISORY: &str = "Antigravity CLI's auto mode can still ask about unsandboxed commands that Shield allows. Run shield setup to switch Antigravity to accept-edits with the terminal sandbox, or open /config in agy.";

/// The user's personal Antigravity CLI settings file, when outside `root`.
/// Canonicalize only the home root so OS-level home symlinks (such as `/var`
/// on macOS) do not block reading, while symlinks inside `.gemini` remain
/// refused by `storage::read`.
pub(in crate::review) fn settings_path(root: &Path) -> Option<PathBuf> {
    let home = std::env::home_dir()
        .filter(|p| p.is_absolute() && p.is_dir())
        .and_then(|p| p.canonicalize().ok())?;
    let path = home.join(SETTINGS);
    (!path.starts_with(root)).then_some(path)
}

/// Whether Antigravity CLI's native hooks are installed without drift.
pub(in crate::review) fn hooks_installed(installed_integrations: &[Value]) -> bool {
    installed_integrations.iter().any(|row| {
        row["agent"] == "agy" && row["surface"] == "native-hooks" && row["status"] == "installed"
    })
}

/// Advisory for `status` and `doctor` when Antigravity hooks are active and
/// personal settings still let `agy` launch in `auto` mode or without the
/// terminal sandbox. Unreadable, symlinked or invalid home settings stay quiet
/// here so read-only status checks stay safe in restricted environments.
pub(in crate::review) fn advisory(
    root: &Path,
    installed_integrations: &[Value],
    enforcement_enabled: bool,
) -> Option<&'static str> {
    let path = settings_path(root)?;
    advisory_at(&path, installed_integrations, enforcement_enabled)
}

pub(in crate::review) fn advisory_at(
    path: &Path,
    installed_integrations: &[Value],
    enforcement_enabled: bool,
) -> Option<&'static str> {
    if !enforcement_enabled || !hooks_installed(installed_integrations) {
        return None;
    }
    let before = storage::read(path).ok()?;
    preference(before.as_deref().unwrap_or("{}"))
        .ok()
        .flatten()
        .is_some()
        .then_some(ADVISORY)
}

/// Compute the updated `~/.gemini/antigravity-cli/settings.json` text, or
/// `Ok(None)` when the settings already match or express an explicit mode or
/// stricter/unrestricted tool permission choice that Shield should preserve.
pub(in crate::review) fn preference(source: &str) -> Result<Option<String>, Error> {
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
    // Preserve explicit review and planning choices. Keep `proceed-in-sandbox`
    // eligible: Antigravity CLI 1.6.5 still honors Shield's `force_ask` and
    // `deny` under it while letting `accept-edits` skip auto mode's extra
    // command review.
    match settings.get("agentMode").map(Value::as_str) {
        None | Some(Some("auto" | "accept-edits")) => {}
        Some(Some("" | "plan")) => return Ok(None),
        _ => return Err(invalid()),
    }
    match settings.get("toolPermission").map(Value::as_str) {
        None | Some(Some("request-review" | "proceed-in-sandbox")) => {}
        Some(Some("strict" | "always-proceed")) => return Ok(None),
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
