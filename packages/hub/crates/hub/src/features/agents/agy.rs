//! Antigravity CLI (`agy`) MCP configuration lookup for Turn #1 exposure.
//!
//! Antigravity CLI 1.6.x starts configured MCP servers lazily on the first
//! interactive or ACP turn, leaving Turn #1 without `call_mcp_tool` or the
//! `<mcp_servers>` prompt block. Reading the checkout's and user's native
//! `mcp_config.json` files lets Hub warm up interactive terminals with `/mcp`
//! and pass eager ACP servers on `agent_run`.

use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

const WORKSPACE_MCP_CONFIG: &str = ".agents/mcp_config.json";
const USER_MCP_CONFIG: &str = ".gemini/config/mcp_config.json";
const MAX_ID_BYTES: usize = 1024;

/// Names of enabled MCP servers configured for `agy` in `checkout` or the
/// user's Antigravity configuration.
pub(crate) fn configured_mcp_server_names(checkout: &Path) -> Vec<String> {
    read_mcp_servers(user_home().as_deref(), checkout)
        .into_keys()
        .collect()
}

/// ACP session setup for an `agy` `agent_run` turn, carrying the enabled
/// workspace and user MCP servers and marking them eager for Antigravity
/// `>= 1.5.26`. Returns `None` when no MCP servers are configured.
pub(crate) fn acp_setup(checkout: &Path) -> Option<canonic_agent_kit::acp::Setup> {
    acp_setup_from(user_home().as_deref(), checkout)
}

fn acp_setup_from(home: Option<&Path>, checkout: &Path) -> Option<canonic_agent_kit::acp::Setup> {
    let entries = read_mcp_servers(home, checkout);
    if entries.is_empty() {
        return None;
    }
    let names: Vec<String> = entries.keys().cloned().collect();
    let servers: Vec<Value> = entries.into_values().collect();
    let mut setup = canonic_agent_kit::acp::Setup::default();
    setup.antigravity_eager_mcp(names);
    setup.servers = servers;
    Some(setup)
}

fn user_home() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .filter(|home| !home.is_empty())
        .map(PathBuf::from)
        .or_else(dirs::home_dir)
}

/// Reads enabled MCP server entries in Antigravity's precedence order:
/// global `~/.gemini/config/mcp_config.json` first, then workspace
/// `.agents/mcp_config.json` overriding entries of the same name (including
/// `"disabled": true` disabling a global entry).
fn read_mcp_servers(home: Option<&Path>, checkout: &Path) -> BTreeMap<String, Value> {
    let mut merged = BTreeMap::new();
    if let Some(home) = home {
        load_config(&home.join(USER_MCP_CONFIG), &mut merged);
    }
    load_config(&checkout.join(WORKSPACE_MCP_CONFIG), &mut merged);
    merged
}

fn load_config(path: &Path, merged: &mut BTreeMap<String, Value>) {
    let Ok(bytes) = std::fs::read(path) else {
        return;
    };
    let Ok(document) = serde_json::from_slice::<Value>(&bytes) else {
        return;
    };
    let Some(servers) = document.get("mcpServers").and_then(Value::as_object) else {
        return;
    };
    for (name, entry) in servers {
        if !valid_id(name) {
            continue;
        }
        let Some(object) = entry.as_object() else {
            continue;
        };
        if object.get("disabled").and_then(Value::as_bool) == Some(true) {
            merged.remove(name);
            continue;
        }
        if let Some(acp_server) = to_acp_server(name, object) {
            merged.insert(name.clone(), acp_server);
        }
    }
}

fn valid_id(value: &str) -> bool {
    !value.trim().is_empty() && value.len() <= MAX_ID_BYTES && !value.chars().any(char::is_control)
}

fn to_acp_server(name: &str, entry: &serde_json::Map<String, Value>) -> Option<Value> {
    if let Some(command) = entry
        .get("command")
        .and_then(Value::as_str)
        .filter(|command| !command.is_empty())
    {
        let args = match entry.get("args") {
            None | Some(Value::Null) => Vec::new(),
            Some(Value::Array(items)) => items
                .iter()
                .map(|item| item.as_str().map(str::to_owned))
                .collect::<Option<Vec<_>>>()?,
            Some(_) => return None,
        };
        let env = pairs(entry.get("env"))?;
        return Some(json!({
            "name": name,
            "command": command,
            "args": args,
            "env": env,
        }));
    }
    let url = entry
        .get("serverUrl")
        .or_else(|| entry.get("url"))
        .and_then(Value::as_str)
        .filter(|url| !url.is_empty())?;
    let headers = pairs(entry.get("headers"))?;
    Some(json!({
        "name": name,
        "type": "http",
        "url": url,
        "headers": headers,
    }))
}

fn pairs(field: Option<&Value>) -> Option<Vec<Value>> {
    match field {
        None | Some(Value::Null) => Some(Vec::new()),
        Some(Value::Object(map)) => {
            let mut entries = BTreeMap::new();
            for (key, value) in map {
                entries.insert(key.as_str(), value.as_str()?);
            }
            Some(
                entries
                    .into_iter()
                    .map(|(name, value)| json!({"name": name, "value": value}))
                    .collect(),
            )
        }
        Some(_) => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn reads_workspace_and_user_mcp_configs_with_workspace_precedence() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        let checkout = temp.path().join("checkout");
        fs::create_dir_all(home.join(".gemini/config")).unwrap();
        fs::create_dir_all(checkout.join(".agents")).unwrap();
        fs::write(
            home.join(USER_MCP_CONFIG),
            json!({
                "mcpServers": {
                    "global": {"command": "global-mcp", "args": ["--flag"], "env": {"B": "2", "A": "1"}},
                    "hub": {"command": "old-hub"},
                    "turned_off": {"command": "gone"}
                }
            })
            .to_string(),
        )
        .unwrap();
        fs::write(
            checkout.join(WORKSPACE_MCP_CONFIG),
            json!({
                "mcpServers": {
                    "hub": {"command": "hub", "args": ["mcp", "serve"]},
                    "remote": {"serverUrl": "https://example.com/mcp", "headers": {"X-Test": "1"}},
                    "turned_off": {"command": "gone", "disabled": true},
                    "malformed": {"command": "bad", "args": [123]}
                }
            })
            .to_string(),
        )
        .unwrap();

        let servers = read_mcp_servers(Some(&home), &checkout);
        assert_eq!(
            servers.keys().cloned().collect::<Vec<_>>(),
            vec!["global", "hub", "remote"]
        );
        assert_eq!(
            servers["global"],
            json!({
                "name": "global",
                "command": "global-mcp",
                "args": ["--flag"],
                "env": [{"name": "A", "value": "1"}, {"name": "B", "value": "2"}]
            })
        );
        assert_eq!(
            servers["hub"],
            json!({
                "name": "hub",
                "command": "hub",
                "args": ["mcp", "serve"],
                "env": []
            })
        );
        assert_eq!(
            servers["remote"],
            json!({
                "name": "remote",
                "type": "http",
                "url": "https://example.com/mcp",
                "headers": [{"name": "X-Test", "value": "1"}]
            })
        );

        let setup = acp_setup_from(Some(&home), &checkout).unwrap();
        let frame = setup
            .open_for_agent(
                &json!({
                    "protocolVersion": 1,
                    "agentInfo": {"name": "Antigravity ACP Server", "version": "1.6.7"},
                    "agentCapabilities": {"loadSession": true}
                }),
                &checkout.canonicalize().unwrap(),
                None,
            )
            .unwrap();
        assert_eq!(
            frame["params"]["_meta"],
            json!({"antigravity": {"eagerMcpServers": ["global", "hub", "remote"]}})
        );
    }

    #[test]
    fn missing_or_empty_configs_produce_no_acp_setup() {
        let temp = tempfile::tempdir().unwrap();
        assert!(acp_setup_from(Some(temp.path()), temp.path()).is_none());
        fs::create_dir_all(temp.path().join(".agents")).unwrap();
        fs::write(temp.path().join(WORKSPACE_MCP_CONFIG), "{not json").unwrap();
        assert!(acp_setup_from(Some(temp.path()), temp.path()).is_none());
    }
}
