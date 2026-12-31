//! Inspect only host-approved profile documents and native server observations.
//! No discovery, network request or timeout policy is implicit.
use super::{Result, Session, Setup, Value, invalid, json, protocol};
use std::collections::{BTreeMap, BTreeSet};

fn unique<'a>(names: &[&'a str]) -> Result<BTreeSet<&'a str>> {
    let mut seen = BTreeSet::new();
    for name in names {
        if !seen.insert(protocol::id(name)?) {
            return Err(invalid());
        }
    }
    Ok(seen)
}

pub(super) fn params(options: &Session<'_>, caps: &Value, setup: &Setup<'_>) -> Result<Value> {
    let profile = unique(setup.profile_servers)?;
    let mut seen = BTreeSet::new();
    let mut servers = Vec::new();
    for server in options.servers {
        let name = protocol::id(server["name"].as_str().ok_or_else(invalid)?)?;
        if profile.contains(name) {
            continue;
        }
        if !seen.insert(name) {
            return Err(invalid());
        }
        servers.push(server.clone());
    }
    if !unique(setup.eager)?.is_subset(&seen) {
        return Err(invalid());
    }
    let session = Session {
        cwd: options.cwd,
        servers: &servers,
        additional_directories: options.additional_directories,
    };
    if setup.allow_unadvertised_http && caps["mcpCapabilities"].is_null() {
        let mut compatible = caps.clone();
        compatible["mcpCapabilities"] = json!({"http":true});
        return session.params(&compatible, false);
    }
    session.params(caps, false)
}

/// Native configuration supplied by the application after resolving the
/// plugin's manifest and settings. Missing manifests do not activate plugins.
pub struct Plugin<'a> {
    pub name: &'a str,
    pub enabled: Option<bool>,
    pub manifest: Option<&'a Value>,
    pub config: &'a Value,
}

fn disabled(entry: &Value) -> Result<bool> {
    let object = entry.as_object().ok_or_else(invalid)?;
    object
        .get("disabled")
        .map(|v| v.as_bool().ok_or_else(invalid))
        .transpose()
        .map(Option::unwrap_or_default)
}

fn collect(names: &mut BTreeSet<String>, prefix: &str, config: &Value) -> Result<()> {
    for (id, server) in config["mcpServers"].as_object().ok_or_else(invalid)? {
        if disabled(server)? {
            continue;
        }
        let name = format!("{prefix}{}", protocol::id(id)?);
        protocol::id(&name)?;
        if !names.insert(name) {
            return Err(invalid());
        }
    }
    Ok(())
}

/// Resolve enabled profile and plugin server names, including explicit
/// overrides of disabled plugins. Never returns server definitions or secrets.
///
/// # Errors
/// Rejects malformed configurations or ambiguous server identities.
pub fn profile(config: Option<&Value>, plugins: &[Plugin<'_>]) -> Result<BTreeSet<String>> {
    let mut names = BTreeSet::new();
    if let Some(config) = config {
        collect(&mut names, "", config)?;
    }
    for plugin in plugins {
        let Some(manifest) = plugin.manifest else {
            continue;
        };
        if plugin.enabled == Some(false) || disabled(manifest)? && plugin.enabled != Some(true) {
            continue;
        }
        collect(
            &mut names,
            &format!("{}_", protocol::id(plugin.name)?),
            plugin.config,
        )?;
    }
    Ok(names)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum State {
    Pending,
    Ready,
    Failed,
    DisabledByAdmin,
}

/// Inspect a single server-state observation. Missing servers remain
/// pending. Failure and administrative denial are terminal but never ready.
///
/// # Errors
/// Rejects malformed or duplicate observations for a selected server.
pub fn observe<'a>(names: &[&'a str], snapshot: &Value) -> Result<BTreeMap<&'a str, State>> {
    let mut states: BTreeMap<_, _> = unique(names)?
        .into_iter()
        .map(|n| (n, State::Pending))
        .collect();
    let mut seen = BTreeSet::new();
    let Some(rows) = snapshot.as_object().ok_or_else(invalid)?.get("states") else {
        return Ok(states);
    };
    for row in rows.as_array().ok_or_else(invalid)? {
        let id = row["spec"]["serverName"].as_str().ok_or_else(invalid)?;
        let Some(slot) = states.get_mut(id) else {
            continue;
        };
        if !seen.insert(id) {
            return Err(invalid());
        }
        *slot = match row["status"].as_str().ok_or_else(invalid)? {
            "MCP_SERVER_STATUS_READY" => State::Ready,
            "MCP_SERVER_STATUS_ERROR" => State::Failed,
            "MCP_SERVER_STATUS_DISABLED_BY_ADMIN" => State::DisabledByAdmin,
            _ => State::Pending,
        };
    }
    Ok(states)
}
