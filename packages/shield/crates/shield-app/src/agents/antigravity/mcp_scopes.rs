//! Antigravity's user and project MCP files, observed read-only for matching.
use crate::{
    agents::{json_mcp, mcp_scopes},
    mcp_connections::Transport,
    review::Error,
};
use serde_json::Value;
use std::path::{Path, PathBuf};

/// Antigravity loads its user servers and `.agents/mcp_config.json` in the
/// workspace and each parent up to its repository root. Shield reads the same
/// folders: the enrolled root's parents up to the folder holding `.git`, then
/// the enrolled root down to the workspace. No trust setting gates them: CLI
/// 1.6.0 called a server from an untrusted folder's file in print mode.
pub(super) fn discover(root: &Path, cwd: &Path) -> Result<mcp_scopes::Observation, Error> {
    let mut observed = mcp_scopes::Observation::new("agy", root, cwd);
    let folders = mcp_scopes::repository_layers(root, cwd)?;
    add(&mut observed, &user_file()?, "host-user")?;
    for directory in folders {
        add(
            &mut observed,
            &directory.join(super::MCP_FILE),
            "host-project",
        )?;
    }
    Ok(observed)
}

pub(super) fn user_file() -> Result<PathBuf, Error> {
    let home = std::env::home_dir()
        .filter(|home| home.is_absolute())
        .ok_or(Error::Invalid(
            "cannot resolve Antigravity configuration scope",
        ))?;
    Ok(home.join(".gemini/config/mcp_config.json"))
}

fn add(
    observed: &mut mcp_scopes::Observation,
    path: &Path,
    scope: &'static str,
) -> Result<(), Error> {
    let Some(source) = observed.read(path)? else {
        return Ok(());
    };
    for (alias, entry) in json_mcp::servers(&source)? {
        observed.add(&alias, observe(&entry), scope)?;
        if entry.get("disabled") == Some(&Value::Bool(true)) {
            observed.disable(&alias);
        }
    }
    Ok(())
}

/// A server Shield can identify from its launch settings. Other settings,
/// such as headers or OAuth, leave the server to Antigravity's permissions.
fn observe(entry: &Value) -> Result<Option<Transport>, Error> {
    let mut fields = entry
        .as_object()
        .cloned()
        .ok_or(Error::Invalid("MCP entry must be an object"))?;
    if fields
        .remove("disabled")
        .is_some_and(|value| !value.is_boolean())
    {
        return Err(Error::Invalid("invalid Antigravity MCP disabled setting"));
    }
    if fields
        .keys()
        .any(|key| !["command", "args", "env", "serverUrl", "url"].contains(&key.as_str()))
    {
        return Ok(None);
    }
    json_mcp::decode(&Value::Object(fields), super::HTTP).map(Some)
}
