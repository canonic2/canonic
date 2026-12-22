//! Claude local/user aliases must not lend project rules to another server.
use crate::{agents::mcp_scopes, review::Error};
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
};

#[derive(Default)]
struct Approvals {
    all: bool,
    enabled: BTreeSet<String>,
}

impl Approvals {
    fn read(&mut self, value: &Value) -> Result<(), Error> {
        if let Some(all) = value.get("enableAllProjectMcpServers") {
            self.all = all
                .as_bool()
                .ok_or(Error::Invalid("invalid MCP approval setting"))?;
        }
        if let Some(enabled) = value.get("enabledMcpjsonServers") {
            for alias in enabled
                .as_array()
                .ok_or(Error::Invalid("invalid MCP approval list"))?
            {
                self.enabled.insert(
                    alias
                        .as_str()
                        .ok_or(Error::Invalid("invalid MCP approval alias"))?
                        .into(),
                );
            }
        }
        Ok(())
    }
}

fn disabled_servers(value: &Value, disabled: &mut BTreeSet<String>) -> Result<(), Error> {
    for key in ["disabledMcpjsonServers", "disabledMcpServers"] {
        if let Some(aliases) = value.get(key) {
            for alias in aliases
                .as_array()
                .ok_or(Error::Invalid("invalid disabled MCP server list"))?
            {
                disabled.insert(
                    alias
                        .as_str()
                        .ok_or(Error::Invalid("invalid disabled MCP server alias"))?
                        .into(),
                );
            }
        }
    }
    Ok(())
}

fn add_servers(
    observed: &mut mcp_scopes::Observation,
    value: &Value,
    scope: &'static str,
) -> Result<(), Error> {
    if let Some(servers) = value.get("mcpServers") {
        let servers = servers
            .as_object()
            .ok_or(Error::Invalid("invalid Claude MCP scope"))?;
        for (alias, entry) in servers {
            observed.add(alias, super::connections::observe(entry), scope)?;
        }
    }
    Ok(())
}

fn observed_document(
    observed: &mut mcp_scopes::Observation,
    path: &Path,
) -> Result<Option<Value>, Error> {
    observed
        .read(path)?
        .map(|source| {
            let value = crate::json::parse(source.as_bytes())
                .map_err(|_| Error::Invalid("invalid Claude MCP scope JSON"))?;
            if !value.is_object() {
                return Err(Error::Invalid("invalid Claude MCP scope object"));
            }
            Ok(value)
        })
        .transpose()
}

/// The canonical `root`, once it is the project whose MCP scopes Claude
/// loaded. Claude loads project and local scopes once, from
/// `CLAUDE_PROJECT_DIR`, while the hook's `cwd` follows the agent's `cd`; when
/// that variable names `root`, a `cwd` elsewhere, such as a sibling worktree,
/// changes nothing. Otherwise `cwd` is the only evidence and must lie in `root`,
/// unless `refuse_other` refuses a different session project first.
fn session_project(root: &Path, cwd: &Path, refuse_other: bool) -> Result<PathBuf, Error> {
    let root = root.canonicalize()?;
    let host = std::env::var_os("CLAUDE_PROJECT_DIR")
        .map(|host| Path::new(&host).canonicalize())
        .transpose()?;
    match host {
        Some(host) if host == root => {}
        Some(_) if refuse_other => {
            return Err(Error::Invalid(
                "Claude session project differs from the enrolled project",
            ));
        }
        _ => {
            mcp_scopes::project_layers(&root, cwd)?;
        }
    }
    Ok(root)
}

pub(super) fn discover(root: &Path, cwd: &Path) -> Result<mcp_scopes::Observation, Error> {
    let mut observed = mcp_scopes::Observation::new("claude", root, cwd);
    let mut disabled = BTreeSet::new();
    let root = session_project(root, cwd, true)?;
    let mut approvals = Approvals::default();
    let mut trusted = false;
    let home = match std::env::var_os("CLAUDE_CONFIG_DIR").filter(|value| !value.is_empty()) {
        Some(directory) => PathBuf::from(directory),
        None => std::env::home_dir().ok_or(Error::Invalid("cannot resolve Claude MCP scope"))?,
    };
    if !home.is_absolute() {
        return Err(Error::Invalid("Claude MCP scope must be absolute"));
    }
    let user_state = observed_document(&mut observed, &home.join(".claude.json"))?;
    let projects = user_state
        .as_ref()
        .and_then(|value| value.get("projects"))
        .map(|projects| {
            projects
                .as_object()
                .ok_or(Error::Invalid("invalid Claude project scopes"))
        })
        .transpose()?;
    if let Some(value) = &user_state {
        add_servers(&mut observed, value, "host-user")?;
        if let Some(projects) = projects
            && let Some(settings) = root.to_str().and_then(|root| projects.get(root))
        {
            add_servers(&mut observed, settings, "host-project")?;
            disabled_servers(settings, &mut disabled)?;
            trusted |= settings
                .get("hasTrustDialogAccepted")
                .and_then(Value::as_bool)
                == Some(true);
        }
    }
    let settings = [
        (
            mcp_scopes::configuration("CLAUDE_CONFIG_DIR", ".claude")?.join("settings.json"),
            true,
        ),
        (root.join(".claude/settings.json"), trusted),
        (root.join(".claude/settings.local.json"), trusted),
    ];
    for (path, trusted) in settings {
        if let Some(value) = observed_document(&mut observed, &path)? {
            disabled_servers(&value, &mut disabled)?;
            if trusted {
                approvals.read(&value)?;
            }
        }
    }
    let hub = hub_servers(&mut observed, &root, user_state.as_ref(), projects);
    let approved = approvals.all || !approvals.enabled.is_empty();
    // Without Claude's approval the file is read only for Hub's record, which
    // must not make a bad `.mcp.json` refuse every other scope.
    let project_servers = if approved {
        observed_document(&mut observed, &root.join(".mcp.json"))?
    } else if !hub.is_empty() {
        observed_document(&mut observed, &root.join(".mcp.json"))
            .ok()
            .flatten()
            .filter(|value| value.get("mcpServers").is_none_or(Value::is_object))
    } else {
        None
    };
    if let Some(value) = project_servers
        && let Some(servers) = value.get("mcpServers")
    {
        for (alias, entry) in servers
            .as_object()
            .ok_or(Error::Invalid("invalid Claude MCP scope"))?
        {
            let source = if approvals.all || approvals.enabled.contains(alias) {
                "host-project"
            } else if hub.get(alias) == Some(entry) {
                // Host-observed evidence, like the other `host-` scopes: policy
                // facts must not present it as a Shield-reviewed connection.
                "host-hub-workspace"
            } else {
                continue;
            };
            observed.add(alias, super::connections::observe(entry), source)?;
        }
    }
    for alias in disabled {
        observed.disable(&alias);
    }
    Ok(observed)
}

/// The `.mcp.json` registrations Hub's record vouches for in its workspace
/// checkout `root`; any other entry still needs Claude's approval. Hub's
/// launch drops a server the user rejected in their Claude state or for the
/// project root, so such a server is never Hub's here. Any problem with these
/// sources binds nothing from Hub rather than refusing other scopes.
fn hub_servers(
    observed: &mut mcp_scopes::Observation,
    root: &Path,
    user_state: Option<&Value>,
    projects: Option<&serde_json::Map<String, Value>>,
) -> BTreeMap<String, Value> {
    use crate::agents::hub_workspace;
    let Some(record) = hub_workspace::record(observed, root, &hub_workspace::CLAUDE) else {
        return BTreeMap::new();
    };
    let mut rejected = BTreeSet::new();
    let mut settings = Vec::new();
    for name in [".claude/settings.json", ".claude/settings.local.json"] {
        match observed_document(observed, &record.project.join(name)) {
            Ok(value) => settings.extend(value),
            Err(_) => return BTreeMap::new(),
        }
    }
    let root_entry = projects.and_then(|projects| projects.get(&record.project_key));
    if user_state
        .into_iter()
        .chain(root_entry)
        .chain(&settings)
        .any(|source| disabled_servers(source, &mut rejected).is_err())
    {
        return BTreeMap::new();
    }
    record
        .servers
        .into_iter()
        .filter(|(alias, _)| !rejected.contains(alias))
        .collect()
}

fn servers(value: &Value, scope: &'static str, alias: &str) -> Result<(), Error> {
    if let Some(servers) = value.get("mcpServers") {
        let servers = servers
            .as_object()
            .ok_or(Error::Invalid("invalid Claude MCP scope"))?;
        mcp_scopes::no_alias("claude", alias, scope, servers.keys().map(String::as_str))?;
    }
    Ok(())
}

fn document(path: &Path) -> Result<Option<Value>, Error> {
    mcp_scopes::read(path)?
        .map(|source| {
            let value = crate::json::parse(source.as_bytes())
                .map_err(|_| Error::Invalid("invalid Claude MCP scope JSON"))?;
            if !value.is_object() {
                return Err(Error::Invalid("invalid Claude MCP scope object"));
            }
            Ok(value)
        })
        .transpose()
}

/// Claude loads project and local MCP scopes once, from the session project.
/// A tool cwd elsewhere, such as a nested worktree with its own `.mcp.json` or
/// `.claude.json` project entry, adds no scope to check.
pub(super) fn check(root: &Path, cwd: &Path, alias: &str) -> Result<(), Error> {
    let root = session_project(root, cwd, false)?;
    let path = match std::env::var_os("CLAUDE_CONFIG_DIR").filter(|value| !value.is_empty()) {
        Some(directory) => PathBuf::from(directory).join(".claude.json"),
        None => std::env::home_dir()
            .map(|home| home.join(".claude.json"))
            .ok_or(Error::Invalid("cannot resolve Claude MCP scope"))?,
    };
    if !path.is_absolute() {
        return Err(Error::Invalid("Claude MCP scope must be absolute"));
    }
    if let Some(value) = document(&path)? {
        // User scope is normally below project scope, but can win in Desktop.
        // Refuse duplicates consistently rather than guessing the host surface.
        servers(&value, "the user scope of Claude's .claude.json", alias)?;
        if let Some(projects) = value.get("projects") {
            let projects = projects
                .as_object()
                .ok_or(Error::Invalid("invalid Claude project scopes"))?;
            for (project, settings) in projects {
                if Path::new(project) == root
                    || Path::new(project)
                        .canonicalize()
                        .is_ok_and(|project| project == root)
                {
                    servers(
                        settings,
                        "this project's local scope in Claude's .claude.json",
                        alias,
                    )?;
                }
            }
        }
    }
    Ok(())
}
