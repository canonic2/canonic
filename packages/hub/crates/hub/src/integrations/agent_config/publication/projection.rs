//! Projects effective servers into desired native entries, one per physical
//! destination entry, refusing settings a selected host cannot represent.

use super::super::{
    Error, Result, identity,
    layout::{Root, Scope},
    model::{
        Argument, Auth, Authority, Connection, Cwd, EnvValue, Hook, HookEvent, HttpUrl,
        RouteReference, RouteStart, Stdio,
    },
    permissions, privacy,
    resolve::{Activation, Effective, Server},
};
use crate::integrations::agent_setup::agents;
use crate::integrations::hosts;
use crate::integrations::hosts::{Feature, Format, NativeConnection, NativeEnv};
use crate::integrations::workspace_mcp;
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
};

pub(super) const CLAUDE_PROJECT_SETTINGS: &str = ".claude/settings.local.json";
pub(super) const CLAUDE_CONNECTION_APPROVALS: &str = "enabledMcpjsonServers";
const CLAUDE_ATTRIBUTION: &str = "attribution";
/// The entry label of the `attribution` setting in reviews and receipts.
pub(crate) const ATTRIBUTION: &str = "setting:attribution";

/// One physical entry: a server key in one native document, or one item of
/// a string list there.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, serde::Serialize)]
pub(crate) struct EntryKey {
    /// Relative to the configuration root, or absolute for a file outside it.
    pub(crate) destination: String,
    /// The object path holding the entry, one key per level, or the list's key.
    pub(crate) key: Vec<String>,
    /// The entry's name, or the list item.
    pub(crate) alias: String,
    /// Whether this is a list item whose desired value is `true` while present.
    pub(crate) list: bool,
}

impl EntryKey {
    pub(crate) fn id(&self) -> String {
        format!(
            "{}|{}|{}{}",
            self.destination,
            self.key.join("\u{1f}"),
            self.alias,
            if self.list { "|list" } else { "" }
        )
    }

    pub(super) fn is_claude_connection_approval(&self) -> bool {
        self.list && self.key == [CLAUDE_CONNECTION_APPROVALS]
    }
}

/// What a projection wants an entry to hold.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Desired {
    pub(crate) bundle_root: Option<String>,
    /// The source command for this exact hook/event, with agent and event expanded.
    /// Absent for entries that are not repairable hook groups.
    pub(crate) hook_template: Option<String>,
    pub(crate) entry: EntryKey,
    pub(crate) format: Format,
    pub(crate) server: String,
    /// Agent whose ID the native stdio launch passes to the server.
    pub(crate) catalog_agent: Option<&'static str>,
    /// Every surface reading this physical entry, selected or not.
    pub(crate) surfaces: Vec<String>,
    pub(crate) value: Value,
    /// Safe connection display when a local override shaped the entry. Kept
    /// separate from the exact bytes used for writes and ownership.
    pub(crate) review: Option<Value>,
    pub(crate) identity: String,
    pub(crate) notes: Vec<String>,
}

/// The selection a publication covers.
#[derive(Clone, Debug, Default)]
pub(crate) struct Selection {
    /// Restrict to these hosts; empty means every effective host.
    pub(crate) agents: Vec<String>,
    /// Restrict to these servers; empty means every server.
    pub(crate) servers: Vec<String>,
}

impl Selection {
    pub(crate) fn server(&self, id: &str) -> bool {
        self.servers.is_empty() || self.servers.iter().any(|s| s == id)
    }

    pub(crate) fn agent(&self, id: &str) -> bool {
        self.agents.is_empty() || self.agents.iter().any(|a| a == id)
    }
}

/// A server omitted from one host because that host cannot represent its
/// connection or authentication and the server did not explicitly target it.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub(crate) struct SkippedServer {
    pub(crate) server: String,
    pub(crate) agent: String,
    pub(crate) reason: String,
}

impl std::fmt::Display for SkippedServer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} on {}: {}", self.server, self.agent, self.reason)
    }
}

pub(crate) fn skipped_reasons(skipped: &[SkippedServer]) -> String {
    skipped
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join("; ")
}

/// Desired entries plus any server/host pairs skipped due to host capabilities.
pub(crate) struct Projection {
    pub(crate) desired: BTreeMap<EntryKey, Desired>,
    pub(crate) skipped: Vec<SkippedServer>,
}

enum HostOutcome<T> {
    Supported(T),
    /// This host lacks a connection or authentication capability for this server.
    Unsupported(String),
}

impl HostOutcome<Value> {
    fn from_entry(result: std::result::Result<Value, hosts::EntryError>) -> Self {
        match result {
            Ok(entry) => Self::Supported(entry),
            Err(error) => Self::Unsupported(entry_reason(&error)),
        }
    }
}

/// Desired entries for the selection, keyed by physical entry.
pub(crate) fn project(
    effective: &Effective,
    selection: &Selection,
    bridge_project: Option<&str>,
    agent_homes: &BTreeMap<String, PathBuf>,
    auth_settings: Option<&Path>,
) -> Result<Projection> {
    let root = &effective.snapshot.root;
    let port = std::cell::LazyCell::new(|| {
        crate::integrations::mcp_auth::workspace_publication_port(auth_settings)
    });
    let workspace_port = || match &*port {
        Ok(port) => Ok(*port),
        Err(error) => Err(Error::CapabilityUnavailable(format!("{error:#}"))),
    };
    for id in &selection.servers {
        if !effective.servers.contains_key(id) {
            return Err(Error::SelectionEmpty(format!(
                "No MCP definition named {id} in .hub/mcp or .hub/local/mcp"
            )));
        }
    }
    // Delegated permissions are Shield's to write; Hub writes none of them.
    let approvals = effective.authority.requested == Authority::Hub;
    let mut refusals = Vec::new();
    let mut skipped = Vec::new();
    let mut desired: BTreeMap<EntryKey, Desired> = BTreeMap::new();
    for server in effective.servers.values() {
        if !selection.server(&server.id) {
            continue;
        }
        match server.activation {
            Activation::Active => {}
            Activation::Disabled | Activation::NoTargets => continue,
            Activation::SelectionEmpty => {
                if !selection.servers.is_empty() {
                    return Err(Error::SelectionEmpty(format!(
                        "{}: none of its agents ({}) is set up in this checkout; add one with `hub setup` or change the server's agents",
                        server.id,
                        server.agents.excluded.join(", ")
                    )));
                }
                continue;
            }
        }
        let mut server_skipped = Vec::new();
        for host in server
            .agents
            .effective
            .iter()
            .filter(|h| selection.agent(h))
        {
            match entries(
                root,
                server,
                host,
                bridge_project,
                agent_homes,
                approvals,
                &workspace_port,
            ) {
                Ok(HostOutcome::Supported(items)) => {
                    record_desired(&mut desired, &mut refusals, host, items);
                }
                Ok(HostOutcome::Unsupported(reason)) => {
                    if can_skip_host(server, selection, host, approvals) {
                        server_skipped.push(SkippedServer {
                            server: server.id.clone(),
                            agent: host.clone(),
                            reason,
                        });
                    } else {
                        refusals.push(format!("{} on {host}: {reason}", server.id));
                    }
                }
                Err(Error::CapabilityUnavailable(reason)) => refusals.push(reason),
                Err(error) => return Err(error),
            }
        }
        // Two surfaces sharing one project file (e.g. Claude Code and Copilot
        // CLI in `.mcp.json`) cannot independently publish and skip the same
        // server: promote any skip whose host reads a written entry to refusal.
        for skip in server_skipped {
            let shared_entry_written = desired.values().any(|item| {
                item.server == server.id
                    && item.surfaces.iter().any(|surface| surface == &skip.agent)
            });
            if shared_entry_written {
                refusals.push(skip.to_string());
            } else {
                skipped.push(skip);
            }
        }
    }
    if refusals.is_empty() {
        project_attribution(effective, selection, agent_homes, &mut desired);
        Ok(Projection { desired, skipped })
    } else {
        Err(Error::CapabilityUnavailable(format!(
            "{UNREPRESENTABLE}{}",
            refusals.join("; ")
        )))
    }
}

fn record_desired(
    desired: &mut BTreeMap<EntryKey, Desired>,
    refusals: &mut Vec<String>,
    host: &str,
    items: Vec<Desired>,
) {
    for item in items {
        if let Some(existing) = desired.get_mut(&item.entry) {
            if existing.value != item.value {
                refusals.push(format!(
                    "{} and {} share {} entry {} but need different values",
                    existing.surfaces.join("/"),
                    host,
                    item.entry.destination,
                    item.entry.alias
                ));
            } else if existing.server != item.server {
                refusals.push(format!(
                    "{} and {} both use entry {} in {}",
                    existing.server, item.server, item.entry.alias, item.entry.destination
                ));
            }
            continue;
        }
        desired.insert(item.entry.clone(), item);
    }
}

fn can_skip_host(server: &Server, selection: &Selection, host: &str, approvals: bool) -> bool {
    // Explicit targets, hooks, exposure limits, and active permission rules
    // must refuse rather than silently skipping a host.
    let has_hook_for_host = server.hooks.iter().any(|hook| {
        hook.agents
            .as_ref()
            .is_none_or(|agents| agents.iter().any(|id| id == host))
    });
    let explicit_permission_target = server
        .permissions
        .agents
        .as_ref()
        .is_some_and(|agents| agents.iter().any(|id| id == host));
    let selected_approvals = server
        .permissions
        .agents
        .as_ref()
        .is_none_or(|agents| agents.iter().any(|id| id == host));
    let has_non_default_permissions = approvals
        && selected_approvals
        && (server.permissions.default.value != super::super::model::DefaultDecision::Ask
            || !server.permissions.tools.is_empty());
    let has_exposure = server.exposure.value.tools.is_some();
    server.agents.requested.value.is_none()
        && selection.servers.is_empty()
        && !has_hook_for_host
        && !explicit_permission_target
        && !has_non_default_permissions
        && !has_exposure
}

/// Claude Code's `attribution.commit` and `attribution.pr`: an empty string
/// turns off that commit trailer or pull request footer. Hub writes `""`
/// for each kind the configuration's `attribution` sets to `false`, into
/// the settings file its hooks and approvals use, and nothing otherwise.
fn project_attribution(
    effective: &Effective,
    selection: &Selection,
    agent_homes: &BTreeMap<String, PathBuf>,
    desired: &mut BTreeMap<EntryKey, Desired>,
) {
    if !selection.servers.is_empty()
        || !selection.agent("claude")
        || !effective.snapshot.agents.iter().any(|a| a == "claude")
    {
        return;
    }
    let destination = claude_settings(&effective.snapshot.root, agent_homes);
    let kinds = [
        ("commit", effective.attribution.commit),
        ("pr", effective.attribution.pr),
    ];
    for (kind, _) in kinds
        .into_iter()
        .filter(|(_, enabled)| *enabled == Some(false))
    {
        let entry = EntryKey {
            destination: destination.clone(),
            key: vec![CLAUDE_ATTRIBUTION.into()],
            alias: kind.into(),
            list: false,
        };
        desired.insert(
            entry.clone(),
            Desired {
                bundle_root: None,
                hook_template: None,
                entry,
                format: Format::Json,
                server: ATTRIBUTION.into(),
                catalog_agent: None,
                surfaces: vec!["claude".into()],
                value: Value::String(String::new()),
                review: None,
                identity: format!("{ATTRIBUTION}:{kind}"),
                notes: Vec::new(),
            },
        );
    }
}

/// How a refusal of hosts that cannot take the definitions begins.
pub(crate) const UNREPRESENTABLE: &str =
    "Selected hosts cannot represent this configuration; revise the agents or definitions: ";

/// The native file for `host`: the catalog's project file, or the user file
/// after the agent's home and XDG overrides. User files outside the home
/// folder are named by absolute path.
fn destination(
    root: &Root,
    host: &str,
    server: &str,
    agent_homes: &BTreeMap<String, PathBuf>,
) -> Result<(String, String, Format)> {
    let refuse =
        |reason: String| Error::CapabilityUnavailable(format!("{server} on {host}: {reason}"));
    let surface = hosts::get(host).expect("resolution admits only catalog hosts");
    match root.scope {
        Scope::Project => {
            let file = surface
                .file(hosts::Scope::Project)
                .map_err(|reason| refuse(reason.into()))?;
            Ok((file.path.into(), file.key.into(), file.format))
        }
        Scope::User => {
            let (path, key, format) =
                agents::file(&root.path, &root.path, agent_homes, host, false)
                    .map_err(|error| refuse(error.to_string()))?;
            let name = path
                .strip_prefix(&root.path)
                .map_or_else(|_| path.clone(), Path::to_path_buf);
            Ok((name.to_string_lossy().into_owned(), key.into(), format))
        }
    }
}

/// The server's entry on `host`, followed by any approval rules the host
/// keeps outside it.
fn entries(
    root: &Root,
    server: &Server,
    host: &str,
    bridge_project: Option<&str>,
    agent_homes: &BTreeMap<String, PathBuf>,
    approvals: bool,
    workspace_port: &impl Fn() -> Result<u16>,
) -> Result<HostOutcome<Vec<Desired>>> {
    let surface = hosts::get(host).expect("resolution admits only catalog hosts");
    let selected_approvals = server
        .permissions
        .agents
        .as_ref()
        .is_none_or(|agents| agents.iter().any(|agent| agent == host));
    let approvals = approvals && selected_approvals;
    let (path, key, format) = destination(root, host, &server.id, agent_homes)?;
    let alias = server.alias(host).to_owned();
    let mut value = match native(root, server, host, &alias, bridge_project, workspace_port)? {
        HostOutcome::Supported(value) => value,
        HostOutcome::Unsupported(reason) => return Ok(HostOutcome::Unsupported(reason)),
    };
    let rules = permissions::project(server, surface, approvals, &mut value)?;
    let mut surfaces = BTreeSet::from([host.to_owned()]);
    // Only project files are shared between surfaces.
    if root.scope == Scope::Project {
        surfaces.extend(
            surface
                .shares_project_file_with
                .iter()
                .map(|s| (*s).to_owned()),
        );
    }
    let identity = identity::connection(root, server, host);
    let catalog_agent = super::catalog::uses_agent(server).then_some(surface.id);
    let mut items = vec![Desired {
        bundle_root: None,
        hook_template: None,
        entry: EntryKey {
            destination: path,
            key: vec![key],
            alias: alias.clone(),
            list: false,
        },
        format,
        server: server.id.clone(),
        catalog_agent,
        surfaces: surfaces.into_iter().collect(),
        value,
        review: server.private().then(|| privacy::connection(server)),
        identity: identity.clone(),
        notes: if selected_approvals {
            Vec::new()
        } else {
            vec![format!(
                "{host}: permissions.agents excludes native approval projection; existing host permissions remain in effect"
            )]
        },
    }];
    let connection_approval = (root.scope == Scope::Project && host == "claude")
        .then(|| (vec![CLAUDE_CONNECTION_APPROVALS.into()], alias));
    if connection_approval.is_some() || !rules.is_empty() {
        let settings = claude_settings(root, agent_homes);
        let tool_rules = rules
            .into_iter()
            .map(|rule| (vec!["permissions".into(), rule.decision.into()], rule.name));
        let approvals = connection_approval.into_iter().chain(tool_rules);
        items.extend(approvals.map(|(key, alias)| Desired {
            bundle_root: None,
            hook_template: None,
            entry: EntryKey {
                destination: settings.clone(),
                key,
                alias,
                list: true,
            },
            format: Format::Json,
            server: server.id.clone(),
            catalog_agent,
            surfaces: vec![host.to_owned()],
            value: Value::Bool(true),
            review: None,
            identity: identity.clone(),
            notes: Vec::new(),
        }));
    }
    items.extend(hook_entries(root, server, host, agent_homes, &identity)?);
    Ok(HostOutcome::Supported(items))
}

/// Claude Code's settings file: the personal, uncommitted
/// local settings in a project, else the user settings in its config folder.
pub(crate) fn claude_settings(root: &Root, agent_homes: &BTreeMap<String, PathBuf>) -> String {
    match root.scope {
        Scope::Project => CLAUDE_PROJECT_SETTINGS.into(),
        Scope::User => {
            let path = agent_homes.get("claude").map_or_else(
                || root.path.join(".claude/settings.json"),
                |directory| directory.join("settings.json"),
            );
            path.strip_prefix(&root.path)
                .map_or_else(|_| path.clone(), Path::to_path_buf)
                .to_string_lossy()
                .into_owned()
        }
    }
}

fn entry_reason(error: &hosts::EntryError) -> String {
    format!("{:?} — {}", error.feature, error.reason)
}

fn refusal(server: &Server) -> impl Fn(hosts::EntryError) -> Error + '_ {
    move |error| {
        Error::CapabilityUnavailable(format!(
            "{} on {}: {}",
            server.id,
            error.host,
            entry_reason(&error)
        ))
    }
}

/// A host must supply configuration-relative project context before Hub can
/// project this placeholder without committing a machine-specific pathname.
fn project_path<'a>(root: &'a Root, server: &Server, host: &str) -> Result<&'a str> {
    let refuse =
        |reason: &str| Error::CapabilityUnavailable(format!("{} on {host}: {reason}", server.id));
    if root.scope == Scope::User {
        return Err(refuse(
            "{project} needs a project; personal definitions have none",
        ));
    }
    Err(refuse(
        "{project} has no verified portable host context; use a server or hook that discovers its project at runtime. Hub will not write an absolute checkout path or substitute the agent's possibly nested working directory",
    ))
}

/// `text` as one POSIX shell word.
fn shell_word(text: &str) -> String {
    format!("'{}'", text.replace('\'', "'\\''"))
}

/// A hook command with `{project}` and `{command}` as one quoted shell word
/// each and `{agent}` and `{event}` as the host's names, in one pass so
/// expansions are not rescanned.
fn hook_command(
    root: &Root,
    server: &Server,
    host: &str,
    event: &str,
    command: &str,
) -> Result<String> {
    let mut result = String::with_capacity(command.len());
    let mut rest = command;
    while let Some(start) = rest.find('{') {
        result.push_str(&rest[..start]);
        rest = &rest[start..];
        let (expansion, length) = if rest.starts_with("{project}") {
            (shell_word(project_path(root, server, host)?), 9)
        } else if rest.starts_with("{agent}") {
            (host.to_owned(), 7)
        } else if rest.starts_with("{event}") {
            (event.to_owned(), 7)
        } else if rest.starts_with("{command}") {
            // The effective command, after any local connection replacement,
            // so a private layer can pin the executable the hooks run.
            let Connection::Stdio(stdio) = &server.connection else {
                return Err(Error::CapabilityUnavailable(format!(
                    "{} on {host}: {{command}} names a stdio server's command; this server is remote",
                    server.id
                )));
            };
            (shell_word(&stdio.command), 9)
        } else {
            ("{".to_owned(), 1)
        };
        result.push_str(&expansion);
        rest = &rest[length..];
    }
    result.push_str(rest);
    Ok(result)
}

/// The host's name for a portable hook event, if it has one.
pub(super) fn native_event(host: &str, event: HookEvent) -> Option<&'static str> {
    if host == "opencode" {
        return match event {
            HookEvent::PreToolUse => Some("tool.execute.before"),
            HookEvent::PostToolUse => Some("tool.execute.after"),
            _ => None,
        };
    }
    if host == "copilot-cli" {
        return match event {
            HookEvent::PreToolUse => Some("preToolUse"),
            HookEvent::PostToolUse => Some("postToolUse"),
            HookEvent::PostToolUseFailure => Some("postToolUseFailure"),
            _ => None,
        };
    }
    if host == "gemini" {
        return match event {
            HookEvent::PreToolUse => Some("BeforeTool"),
            HookEvent::PostToolUse => Some("AfterTool"),
            _ => None,
        };
    }
    if host == "agy" {
        return match event {
            HookEvent::PreToolUse => Some("PreToolUse"),
            HookEvent::PostToolUse => Some("PostToolUse"),
            _ => None,
        };
    }
    let name = match event {
        HookEvent::PreToolUse => "PreToolUse",
        HookEvent::PostToolUse => "PostToolUse",
        HookEvent::PostToolUseFailure if host == "claude" => "PostToolUseFailure",
        HookEvent::PermissionRequest => "PermissionRequest",
        HookEvent::UserPromptSubmit => "UserPromptSubmit",
        HookEvent::SessionStart => "SessionStart",
        HookEvent::Stop => "Stop",
        HookEvent::SessionEnd => "SessionEnd",
        HookEvent::Interrupt if host == "codex" => "Interrupt",
        HookEvent::PostToolUseFailure | HookEvent::Interrupt => return None,
    };
    matches!(host, "claude" | "codex").then_some(name)
}

/// The file holding the host's native hooks.
fn hooks_file(
    root: &Root,
    host: &str,
    server: &str,
    agent_homes: &BTreeMap<String, PathBuf>,
) -> Result<String> {
    if host == "claude" {
        return Ok(claude_settings(root, agent_homes));
    }
    if host == "opencode" {
        let file = format!("plugins/{server}.js");
        return Ok(match root.scope {
            Scope::Project => format!(".opencode/{file}"),
            Scope::User => {
                let path = agent_homes
                    .get("xdg")
                    .filter(|p| p.is_absolute())
                    .map_or_else(
                        || root.path.join(".config/opencode"),
                        |dir| dir.join("opencode"),
                    )
                    .join(file);
                path.strip_prefix(&root.path)
                    .unwrap_or(&path)
                    .to_string_lossy()
                    .into_owned()
            }
        });
    }
    if host == "copilot-cli" {
        let file = format!("hooks/{server}.json");
        return Ok(match root.scope {
            Scope::Project => format!(".github/{file}"),
            Scope::User => {
                let home = agent_homes
                    .get(host)
                    .map_or_else(|| root.path.join(".copilot"), Clone::clone);
                if !home.is_absolute() {
                    return Err(Error::CapabilityUnavailable(
                        "COPILOT_HOME must be an absolute path".into(),
                    ));
                }
                let path = home.join(file);
                path.strip_prefix(&root.path)
                    .unwrap_or(&path)
                    .to_string_lossy()
                    .into_owned()
            }
        });
    }
    if host == "gemini" || host == "agy" {
        let relative = if host == "gemini" {
            ".gemini/settings.json"
        } else {
            ".agents/hooks.json"
        };
        return Ok(match root.scope {
            Scope::Project => relative.into(),
            Scope::User => {
                let path = if host == "gemini" {
                    agent_homes.get(host).unwrap_or(&root.path).join(relative)
                } else {
                    root.path.join(".gemini/config/hooks.json")
                };
                path.strip_prefix(&root.path)
                    .unwrap_or(&path)
                    .to_string_lossy()
                    .into_owned()
            }
        });
    }
    Ok(match root.scope {
        Scope::Project => ".codex/hooks.json".into(),
        Scope::User => {
            let path = agent_homes
                .get("codex")
                .map_or_else(|| root.path.join(".codex"), Clone::clone)
                .join("hooks.json");
            path.strip_prefix(&root.path)
                .map_or_else(|_| path.clone(), Path::to_path_buf)
                .to_string_lossy()
                .into_owned()
        }
    })
}

/// One hook group per event of each of the server's hooks that `host` gets,
/// as an item of that event's list. A group's compact JSON is its identity.
pub(super) fn hook_entries(
    root: &Root,
    server: &Server,
    host: &str,
    agent_homes: &BTreeMap<String, PathBuf>,
    identity: &str,
) -> Result<Vec<Desired>> {
    let refuse =
        |reason: String| Error::CapabilityUnavailable(format!("{} on {host}: {reason}", server.id));
    let targets_host = |hook: &&Hook| {
        hook.agents
            .as_ref()
            .is_none_or(|agents| agents.iter().any(|a| a == host))
    };
    let mut hooks = server.hooks.iter().filter(targets_host).peekable();
    if hooks.peek().is_none() {
        return Ok(Vec::new());
    }
    if let Some(reason) = hosts::get(host)
        .expect("resolution admits only catalog hosts")
        .support(Feature::Hooks)
        .reason()
    {
        return Err(refuse(format!("cannot install hooks: {reason}")));
    }
    let destination = hooks_file(root, host, &server.id, agent_homes)?;
    if host == "opencode" {
        return opencode_plugin_entries(server, destination, hooks, identity);
    }
    let mut items = Vec::new();
    for hook in hooks {
        let Some(command) = hook.command.as_deref() else {
            return Err(refuse(
                "plugin hooks are only supported for OpenCode".into(),
            ));
        };
        if !matches!(host, "gemini" | "agy") && (hook.name.is_some() || hook.description.is_some())
        {
            return Err(refuse(
                "named hook metadata is unsupported for this host".into(),
            ));
        }
        if host == "agy" && (hook.status_message.is_some() || hook.description.is_some()) {
            return Err(refuse(
                "hook status messages and descriptions are unsupported for this host".into(),
            ));
        }
        let name = hook
            .name
            .clone()
            .unwrap_or_else(|| format!("hub-{}", server.id));
        let mut definition = json!({"enabled":true});
        for event in &hook.events {
            let native = native_event(host, *event)
                .ok_or_else(|| refuse(format!("has no {event:?} hook event")))?;
            let group = hook_group(
                hook,
                host,
                &name,
                hook_command(root, server, host, native, command)?,
            )
            .map_err(refuse)?;
            if host == "agy" {
                definition[native] = json!([group]);
                continue;
            }
            items.push(Desired {
                catalog_agent: None,
                bundle_root: None,
                hook_template: Some(command.replace("{agent}", host).replace("{event}", native)),
                entry: EntryKey {
                    destination: destination.clone(),
                    key: vec!["hooks".into(), native.into()],
                    alias: group.to_string(),
                    list: true,
                },
                format: Format::Json,
                server: server.id.clone(),
                surfaces: vec![host.to_owned()],
                value: Value::Bool(true),
                review: None,
                identity: identity.to_owned(),
                notes: Vec::new(),
            });
        }
        if host == "agy" {
            items.extend(agy_hook_entries(
                &destination,
                &name,
                &server.id,
                identity,
                &definition,
            ));
        }
    }
    Ok(items)
}

fn agy_hook_entries(
    destination: &str,
    name: &str,
    server: &str,
    identity: &str,
    definition: &Value,
) -> Vec<Desired> {
    definition
        .as_object()
        .expect("native hook definition")
        .iter()
        .map(|(field, value)| Desired {
            catalog_agent: None,
            bundle_root: None,
            hook_template: None,
            entry: EntryKey {
                destination: destination.to_owned(),
                key: vec![name.to_owned()],
                alias: field.clone(),
                list: false,
            },
            format: Format::Json,
            server: server.to_owned(),
            surfaces: vec!["agy".into()],
            value: value.clone(),
            review: None,
            identity: identity.into(),
            notes: vec![],
        })
        .collect()
}

fn opencode_plugin_entries<'a>(
    server: &Server,
    destination: String,
    hooks: impl Iterator<Item = &'a Hook>,
    identity: &str,
) -> Result<Vec<Desired>> {
    let refuse = |reason: String| {
        Error::CapabilityUnavailable(format!("{} on opencode: {reason}", server.id))
    };
    let hooks: Vec<_> = hooks.collect();
    if hooks.len() > 1 {
        return Err(refuse(
            "at most one OpenCode V1 plugin hook per server".into(),
        ));
    }
    let hook = hooks[0];
    let Some(plugin) = hook.plugin.as_deref() else {
        return Err(refuse(
            "OpenCode V1 requires a plugin module rather than a shell command hook".into(),
        ));
    };
    for event in &hook.events {
        native_event("opencode", *event)
            .ok_or_else(|| refuse(format!("has no {event:?} hook event")))?;
    }
    Ok(vec![Desired {
        catalog_agent: None,
        bundle_root: None,
        hook_template: None,
        entry: EntryKey {
            destination,
            key: Vec::new(),
            alias: format!("{}.js", server.id),
            list: false,
        },
        format: Format::Json,
        server: server.id.clone(),
        surfaces: vec!["opencode".to_owned()],
        value: super::files::value(plugin.as_bytes(), 0),
        review: None,
        identity: identity.to_owned(),
        notes: Vec::new(),
    }])
}

fn hook_group(
    hook: &Hook,
    host: &str,
    name: &str,
    command: String,
) -> std::result::Result<Value, String> {
    if host == "copilot-cli" && (hook.matcher.is_some() || hook.status_message.is_some()) {
        return Err("hook matchers and status messages are unsupported for Copilot CLI".into());
    }
    let mut handler = serde_json::Map::new();
    handler.insert("type".into(), json!("command"));
    handler.insert("command".into(), Value::String(command));
    if let Some(timeout) = hook.timeout {
        handler.insert(
            if host == "copilot-cli" {
                "timeoutSec"
            } else {
                "timeout"
            }
            .into(),
            json!(if host == "gemini" {
                timeout * 1000
            } else {
                timeout
            }),
        );
    }
    if host == "copilot-cli" {
        return Ok(Value::Object(handler));
    }
    if host == "gemini" {
        if hook.status_message.is_some() {
            return Err("hook status messages are unsupported for Gemini".into());
        }
        handler.insert("name".into(), json!(name));
        if let Some(description) = &hook.description {
            handler.insert("description".into(), json!(description));
        }
    }
    if let Some(message) = &hook.status_message {
        handler.insert("statusMessage".into(), json!(message));
    }
    let mut group = serde_json::Map::new();
    if let Some(matcher) = &hook.matcher {
        group.insert("matcher".into(), json!(matcher));
    }
    group.insert("hooks".into(), json!([handler]));
    Ok(Value::Object(group))
}

fn stdio_entry(
    root: &Root,
    server: &Server,
    stdio: &Stdio,
    host: &str,
    alias: &str,
) -> Result<HostOutcome<Value>> {
    let stdio = stdio.for_agent(Some(host));
    if stdio.uses_workspace_ports() {
        workspace_support(root, server, host)?;
        let definition = workspace_mcp::pack(&Connection::Stdio(stdio.into_owned()).to_value())
            .map_err(Error::Other)?;
        return hosts::entry(
            host,
            alias,
            &NativeConnection::Stdio {
                command: "hub",
                args: &["mcp".into(), "workspace-launch".into(), definition],
                cwd: None,
                env: &BTreeMap::new(),
            },
        )
        .map(HostOutcome::Supported)
        .map_err(refusal(server));
    }
    let cwd = match &stdio.cwd {
        // The entry names no folder: agents start it in their own working
        // folder, the project root when the agent is started there.
        Cwd::Project => None,
        Cwd::Relative(_) => {
            return Err(Error::CapabilityUnavailable(format!(
                "{} on {host}: no host has a verified project-relative working directory; use `cwd: project`",
                server.id
            )));
        }
        Cwd::Absolute(path) => Some(path.as_str()),
    };
    if !stdio.inherit_env {
        return Err(Error::CapabilityUnavailable(format!(
            "{} on {host}: no host has a verified way to launch without the inherited environment",
            server.id
        )));
    }
    let env: BTreeMap<String, NativeEnv> = stdio
        .env
        .iter()
        .map(|(name, value)| {
            let value = match value {
                EnvValue::Literal(text) => NativeEnv::Literal(text.clone()),
                EnvValue::Reference(reference) => NativeEnv::Reference(reference.from_env.clone()),
                EnvValue::Port(_) => unreachable!("workspace references use the Hub launcher"),
            };
            (name.clone(), value)
        })
        .collect();
    let args = stdio
        .args
        .iter()
        .map(|arg| {
            let Argument::Literal(value) = arg else {
                unreachable!("workspace references use the Hub launcher");
            };
            match value.as_str() {
                "{project}" => project_path(root, server, host).map(str::to_owned),
                _ => Ok(value.clone()),
            }
        })
        .collect::<Result<Vec<_>>>()?;
    Ok(HostOutcome::from_entry(hosts::entry(
        host,
        alias,
        &NativeConnection::Stdio {
            command: &stdio.command,
            args: &args,
            cwd,
            env: &env,
        },
    )))
}

fn workspace_support(root: &Root, server: &Server, host: &str) -> Result<()> {
    if root.scope != Scope::Project
        || !matches!(host, "claude" | "codex")
        || !cfg!(target_os = "macos")
    {
        return Err(Error::CapabilityUnavailable(format!(
            "{} on {host}: workspace MCP connections need project scope and Claude Code or Codex on macOS. Select a supported agent on macOS or disable this server in .hub/local/config.yml for this checkout",
            server.id
        )));
    }
    Ok(())
}

fn workspace_catalog_address(
    root: &Root,
    server: &Server,
    route: &RouteReference,
) -> Result<String> {
    if root.source != Path::new(super::super::layout::SOURCE) {
        return Err(Error::CapabilityUnavailable(format!(
            "{}: shared workspace catalogs require .hub/mcp",
            server.id
        )));
    }
    workspace_mcp::catalog::Snapshot::read(&root.path, &server.id, route).map_err(Error::Other)?;
    let startup = if route.start == RouteStart::OnCall {
        Some(
            workspace_mcp::startup_identity(&root.path, route)
                .map_err(Error::Other)?
                .1,
        )
    } else {
        None
    };
    let address = workspace_mcp::catalog::Address {
        server: server.id.clone(),
        route: route.clone(),
        exposure: server.exposure.value.tools.clone(),
        approval: None,
        startup,
    };
    let packed = workspace_mcp::pack(&address).map_err(Error::Other)?;
    Ok(format!("{}{packed}", workspace_mcp::catalog::PREFIX))
}

fn native(
    root: &Root,
    server: &Server,
    host: &str,
    alias: &str,
    bridge_project: Option<&str>,
    workspace_port: &impl Fn() -> Result<u16>,
) -> Result<HostOutcome<Value>> {
    // A Hub-owned login reaches the server through Hub's passthrough, whose
    // address names the session; only agents whose headers helper starts Hub
    // can use it.
    if let Some(bridge) = identity::bridge(server, bridge_project)? {
        let client = match host {
            "claude" => crate::integrations::native_client::Client::Claude,
            "codex" => crate::integrations::native_client::Client::Codex,
            _ => {
                return Ok(HostOutcome::Unsupported(
                    "a Hub-owned login needs an agent whose headers helper starts Hub (Claude Code or Codex)".into(),
                ));
            }
        };
        return Ok(HostOutcome::Supported(bridge.entry_running(client, "hub")));
    }
    match &server.connection {
        Connection::Stdio(stdio) => stdio_entry(root, server, stdio, host, alias),
        Connection::Http(http) => {
            let url = match &http.url {
                HttpUrl::Literal(url) => url,
                HttpUrl::Route(route) => {
                    workspace_support(root, server, host)?;
                    let encoded = if route.catalog {
                        workspace_catalog_address(root, server, route)?
                    } else {
                        workspace_mcp::pack(route).map_err(Error::Other)?
                    };
                    let port = workspace_port()?;
                    let url = format!(
                        "http://127.0.0.1:{port}{}{encoded}",
                        workspace_mcp::PROXY_PATH
                    );
                    let mut entry = hosts::entry(
                        host,
                        alias,
                        &NativeConnection::Http {
                            url: &url,
                            headers: &http.headers,
                            oauth: None,
                        },
                    )
                    .map_err(refusal(server))?;
                    let helper = if host == "claude" {
                        "headersHelper"
                    } else {
                        "http_headers_helper"
                    };
                    let catalog = if route.catalog { " --catalog" } else { "" };
                    entry[helper] = if port == crate::integrations::mcp_config::bridge::PORT {
                        json!(format!("hub mcp workspace-headers{catalog}"))
                    } else {
                        json!(format!("hub mcp workspace-headers --port {port}{catalog}"))
                    };
                    return Ok(HostOutcome::Supported(entry));
                }
            };
            let oauth = match &http.auth {
                Auth::None => None,
                Auth::NativeOAuth {
                    client_id,
                    callback,
                    scopes,
                } => {
                    if scopes.is_some() {
                        return Err(Error::CapabilityUnavailable(format!(
                            "{} on {host}: no host adapter writes requested OAuth scopes",
                            server.id
                        )));
                    }
                    let callback = server
                        .targets
                        .value
                        .get(host)
                        .and_then(|target| target.oauth.as_ref())
                        .unwrap_or(callback);
                    Some(hosts::NativeOAuth {
                        client_id,
                        callback_url: &callback.callback_url,
                        callback_port: callback.callback_port,
                    })
                }
                Auth::HubOAuth { .. } | Auth::HubSecret { .. } => {
                    unreachable!("Hub-owned authentication publishes a bridge")
                }
            };
            Ok(HostOutcome::from_entry(hosts::entry(
                host,
                alias,
                &NativeConnection::Http {
                    url,
                    headers: &http.headers,
                    oauth,
                },
            )))
        }
    }
}
