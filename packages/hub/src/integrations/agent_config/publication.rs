//! Reviewed publication of resolved configuration into the chosen agents'
//! native files: per-entry ownership through private receipts, which also
//! record the chosen agents, one destination lock scheme shared with
//! own-server setup, a journal written before the first effect, and
//! finishing or discarding an interrupted publication in the next setup.

pub(crate) mod checkout;
mod claude_approvals;
mod credentials;
pub(crate) mod files;
pub(crate) mod hooks;
mod managed;
pub(crate) mod projection;
pub(crate) mod state;
pub(crate) mod unfinished;

use super::{
    Error, Result, catalog,
    layout::{self, Root, Scope},
    resolve::Effective,
    sources::Snapshot,
    summary::DEFERRED_NOTICE_PREFIX,
};
use crate::integrations::agent_config::publication::projection::{Desired, EntryKey, Selection};
use crate::integrations::agent_config::publication::state::{
    Effect, Operation, OperationState, Receipt, Receipts, SourceEdit,
};
use crate::integrations::agent_setup::{document, storage};
use crate::integrations::hosts::Format;
use crate::integrations::mcp_config::bridge;
use crate::integrations::mcp_config::bridge::BridgeArgs;
use crate::integrations::{hosts, mcp_project};
use serde::Serialize;
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
};

/// Host-side inputs, explicit so tests own them.
#[derive(Clone, Debug)]
pub(crate) struct Environment {
    /// Destination locks shared with `hub mcp setup`.
    pub(crate) lock_dir: PathBuf,
    /// Agent home and XDG overrides that move user configuration files.
    pub(crate) agent_homes: BTreeMap<String, PathBuf>,
    /// Local passthrough settings, read only when publishing workspace HTTP entries.
    pub(crate) auth_settings: Option<PathBuf>,
}

impl Environment {
    pub(crate) fn native() -> Result<Self> {
        let (home, lock_dir) = crate::integrations::agent_setup::native_state()
            .map_err(|error| Error::Other(anyhow::anyhow!("{error}")))?;
        let auth_settings = super::super::mcp_auth::Home::locate(
            &super::super::mcp_auth::Overrides::from_environment(),
        )
        .map_err(Error::Other)?
        .settings();
        let mut agent_homes = crate::integrations::agent_setup::agent_homes();
        agent_homes.insert(
            "codex".into(),
            crate::integrations::agent_setup::codex_home(&agent_homes, &home),
        );
        agent_homes.insert("claude".into(), claude_approvals::config_dir(|| Ok(home))?);
        Ok(Self {
            lock_dir,
            agent_homes,
            auth_settings: Some(auth_settings),
        })
    }
}

/// What publication does to one entry.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Action {
    Add,
    Update,
    Remove,
    Unchanged,
    /// The entry already holds the desired value; Hub records ownership.
    Adopt,
    /// The entry holds the desired value without Hub ownership; removal would
    /// leave it in place.
    ExactMatchUnowned,
    /// An owned entry is already gone; Hub drops its receipt.
    Forget,
}

impl Action {
    fn writes(self) -> bool {
        matches!(self, Self::Add | Self::Update | Self::Remove)
    }

    fn changes(self) -> bool {
        !matches!(self, Self::Unchanged | Self::ExactMatchUnowned)
    }
}

#[derive(Clone, Debug, Serialize)]
pub(crate) struct Row {
    pub(crate) action: Action,
    pub(crate) server: String,
    pub(crate) destination: String,
    pub(crate) alias: String,
    pub(crate) surfaces: Vec<String>,
    /// A local override shaped this entry; its values are redacted.
    pub(crate) private: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub(crate) connection_approval: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) entry: Option<Value>,
}

struct Document {
    path: PathBuf,
    whole: bool,
    format: Format,
    before: Option<String>,
    after: Option<String>,
}

/// Added native approvals need a decision; generated prompt-only tool entries
/// and equivalent rewrites of an owned connection do not.
fn approval_increases(before: Option<&Value>, after: &Value) -> bool {
    let Some(fields) = after.as_object() else {
        return false;
    };
    fields.iter().any(|(key, value)| {
        let previous = before.and_then(|before| before.get(key));
        (matches!(
            key.as_str(),
            "approval_mode" | "default_tools_approval_mode"
        ) && value == "approve"
            && previous != Some(value))
            || approval_increases(previous, value)
    })
}

/// Removing an exposure or deny list can make tools callable again. Removing
/// an exact prompt can also expose the server's existing allow default.
fn native_permission_change(before: Option<&Value>, after: &Value) -> bool {
    if approval_increases(before, after) {
        return true;
    }
    for field in ["enabled_tools", "disabled_tools"] {
        if before.and_then(|value| value.get(field)) != after.get(field) {
            return true;
        }
    }
    after["default_tools_approval_mode"] == "approve"
        && before
            .and_then(|value| value.get("tools"))
            .and_then(Value::as_object)
            .is_some_and(|tools| {
                tools.iter().any(|(name, previous)| {
                    previous["approval_mode"] == "prompt"
                        && after["tools"][name.as_str()]["approval_mode"] != "prompt"
                })
            })
}

struct ReviewNote {
    message: String,
    /// `None` applies to the publication as a whole. An empty list applies
    /// only to the full inventory.
    entries: Option<Vec<String>>,
}

impl ReviewNote {
    fn publication(message: String) -> Self {
        Self {
            message,
            entries: None,
        }
    }

    fn entries(message: String, entries: impl IntoIterator<Item = String>) -> Self {
        Self {
            message,
            entries: Some(entries.into_iter().collect()),
        }
    }
}

/// An immutable reviewed candidate.
pub(crate) struct Plan {
    root: Root,
    snapshot: Snapshot,
    receipts_before: Option<Vec<u8>>,
    /// Project-wide identity evidence, including unselected native files.
    bridge_ids_before: Option<BTreeSet<String>>,
    /// A linked checkout's project identity evidence, rechecked before writes.
    bridge_project_before: Option<credentials::ProjectEvidence>,
    confirmation: Confirmation,
    workspace_approved_before: bool,
    receipts_after: Receipts,
    receipts_changed: bool,
    documents: BTreeMap<String, Document>,
    inherited_inputs: BTreeMap<PathBuf, Option<String>>,
    catalog_inputs: BTreeMap<PathBuf, Option<Vec<u8>>>,
    effects: Vec<Effect>,
    operation: String,
    sequence: u64,
    rows: Vec<Row>,
    notes: Vec<ReviewNote>,
    permission_notices: BTreeSet<String>,
    named_allowances: BTreeMap<String, usize>,
    unreconciled_hooks: BTreeSet<String>,
    /// Review fields the caller adds, such as where the agent choice came from.
    extra: serde_json::Map<String, Value>,
}

/// The decision and capability changes shown in the concise review.
struct Confirmation {
    required: bool,
    hooks: bool,
    approvals: bool,
}

impl Plan {
    pub(super) fn retained_bytes(&self, limit: usize) -> usize {
        let inputs = self.snapshot.payload_bytes()
            + self.receipts_before.as_ref().map_or(0, Vec::len)
            + self
                .inherited_inputs
                .values()
                .flatten()
                .map(String::len)
                .sum::<usize>()
            + self
                .catalog_inputs
                .values()
                .flatten()
                .map(Vec::len)
                .sum::<usize>()
            + self
                .documents
                .values()
                .map(|document| {
                    document.before.as_ref().map_or(0, String::len)
                        + document.after.as_ref().map_or(0, String::len)
                })
                .sum::<usize>()
            + self
                .notes
                .iter()
                .map(|note| {
                    note.message.len()
                        + note
                            .entries
                            .iter()
                            .flatten()
                            .map(String::len)
                            .sum::<usize>()
                })
                .sum::<usize>();
        let output = (
            &self.receipts_after,
            &self.effects,
            &self.rows,
            &self.permission_notices,
            &self.named_allowances,
            &self.extra,
        );
        let bytes =
            canonic_mcp_kit::json::measure(&output, limit.saturating_sub(inputs), &|| Ok(()));
        inputs + bytes.unwrap_or(limit + 1)
    }
}

fn empty_document(format: Format) -> &'static str {
    match format {
        Format::Json | Format::Jsonc | Format::Yaml => "{}\n",
        Format::Toml => "",
    }
}

fn codec(error: &crate::integrations::agent_setup::Error, path: &str) -> Error {
    Error::OwnershipConflict(format!("{path}: {error}; fix the file, then review again"))
}

fn inherited_text(
    inputs: &mut BTreeMap<PathBuf, Option<String>>,
    path: PathBuf,
) -> Result<Option<&str>> {
    use std::collections::btree_map::Entry;

    Ok(match inputs.entry(path) {
        Entry::Occupied(entry) => entry.into_mut(),
        Entry::Vacant(entry) => {
            let before = files::read(entry.key(), false)?;
            entry.insert(before)
        }
    }
    .as_deref())
}

/// Whether `item` was in the list at `key`, and the text with it present or
/// absent. Lists are a top-level string list, Claude Code's
/// `permissions.allow`, or a `hooks.<event>` list whose item is a hook group's
/// compact JSON.
fn list_edit(
    text: &str,
    key: &[String],
    item: &str,
    present: bool,
) -> crate::integrations::agent_setup::Result<(bool, String)> {
    match key {
        [hooks, event] if hooks == "hooks" => {
            let group: Value = serde_json::from_str(item).map_err(|_| {
                crate::integrations::agent_setup::Error::invalid("Invalid recorded hook group")
            })?;
            document::hook_group(text, event, &group, present)
        }
        [permissions, decision] if permissions == "permissions" => {
            let item = [item.to_owned()];
            let (none, one): (&[String], &[String]) = (&[], &item);
            let (remove, add) = if present { (none, one) } else { (one, none) };
            document::permission_list(text, decision, remove, add)
                .map(|(before, after)| (before.contains(&item[0]), after))
        }
        _ => document::list_item(text, &key[0], item, present),
    }
}

/// The entry's current value; a present list item reads as `true`.
fn observed(
    text: Option<&str>,
    format: Format,
    key: &[String],
    alias: &str,
    list: bool,
    path: &str,
) -> Result<Option<Value>> {
    let Some(text) = text else {
        return Ok(None);
    };
    if key.is_empty() {
        return serde_json::from_str(text)
            .map(Some)
            .map_err(|_| Error::RecoveryRequired("Invalid native file envelope".into()));
    }
    if list {
        return list_edit(text, key, alias, true)
            .map(|(present, _)| present.then_some(Value::Bool(true)))
            .map_err(|error| codec(&error, path));
    }
    let key: Vec<&str> = key.iter().map(String::as_str).collect();
    document::edit_path(text, format, &key, alias, None)
        .map(|(before, _)| before)
        .map_err(|error| codec(&error, path))
}

/// `text` with the entry set to `desired`, or removed for `None`.
fn written(
    text: &str,
    format: Format,
    key: &[String],
    alias: &str,
    list: bool,
    desired: Option<&Value>,
    path: &str,
) -> Result<String> {
    if key.is_empty() {
        return Ok(desired.map_or_else(String::new, Value::to_string));
    }
    let edited = if list {
        list_edit(text, key, alias, desired.is_some()).map(|(_, text)| text)
    } else {
        let key: Vec<&str> = key.iter().map(String::as_str).collect();
        document::edit_path(text, format, &key, alias, desired).map(|(_, text)| text)
    };
    edited.map_err(|error| codec(&error, path))
}

pub(super) fn unresolved(root: &Root) -> Result<()> {
    if let Some(operation) = state::operations(root)?
        .into_iter()
        .find(|operation| !operation.state.terminal())
    {
        return Err(Error::RecoveryRequired(format!(
            "Publication {} is unfinished; run `{}` to finish or discard it",
            operation.id,
            setup_command(root)
        )));
    }
    Ok(())
}

/// The setup command that finishes or discards this scope's publication.
fn setup_command(root: &Root) -> &'static str {
    if root.scope == Scope::User {
        "hub setup --scope user"
    } else {
        "hub setup"
    }
}

/// Project IDs in owned bridge entries and in Claude and Codex project files.
fn bridge_ids(root: &Root, receipts: &Receipts) -> Result<BTreeSet<String>> {
    let mut ids: BTreeSet<String> = receipts
        .entries
        .values()
        .filter_map(|receipt| BridgeArgs::from_entry(&receipt.value))
        .filter_map(|args| args.project_id)
        .collect();
    ids.extend(bridge::project_ids(&root.path).map_err(Error::Other)?);
    Ok(ids)
}

/// The default project ID: the unique legacy identity in use, else a new one.
fn bridge_project(ids: &BTreeSet<String>) -> Result<String> {
    match ids.len() {
        0 => bridge::new_project_id().map_err(Error::Other),
        1 => Ok(ids.iter().next().expect("one ID").clone()),
        _ => Err(Error::OwnershipConflict(
            "Default bridge entries in this project carry different project IDs; set connection.auth.credential.id on the affected definitions or make the default entries match before publishing".into(),
        )),
    }
}

fn needs_project_bridge(effective: &Effective) -> bool {
    use super::model::{Connection, CredentialScope};
    effective.servers.values().any(|server| {
        matches!(&server.connection, Connection::Http(http) if http.auth.credential()
            .is_some_and(|credential| credential.scope == CredentialScope::Project))
    })
}

/// Whether `pattern`, where `*` matches any run of characters, matches `name`.
fn glob(pattern: &str, name: &str) -> bool {
    match pattern.split_once('*') {
        None => pattern == name,
        Some((head, rest)) => {
            name.starts_with(head)
                && (0..=name.len() - head.len())
                    .filter(|&skip| name.is_char_boundary(head.len() + skip))
                    .any(|skip| glob(rest, &name[head.len() + skip..]))
        }
    }
}

/// Review notes naming each published server whose agents run every tool
/// without asking, so the confirmation shows that scope.
fn whole_server_approvals(
    effective: &Effective,
    selection: &Selection,
    deferred: &Deferred<'_>,
) -> Vec<ReviewNote> {
    use super::{
        model::{Authority, DefaultDecision},
        resolve::Activation,
    };
    if effective.authority.requested != Authority::Hub {
        return Vec::new();
    }
    effective
        .servers
        .values()
        .filter(|server| {
            server.activation == Activation::Active
                && selection.server(&server.id)
                && server.permissions.default.value == DefaultDecision::Allow
        })
        .filter_map(|server| {
            let mut hosts = approval_agents(server, selection);
            hosts.retain(|host| !deferred.contains_key(&catalog::key(server, host)));
            (!hosts.is_empty()).then(|| {
                let all = server.permissions.tools.values().all(|tool| tool.value == super::model::Decision::Allow)
                    && server.exposure.value.tools.is_none();
                let message = if all {
                    format!("{}: {} run every tool without asking, including tools the server adds later (`permissions.default: allow`)", server.id, hosts.join(", "))
                } else {
                    format!("{}: {} default to Allow with exact tool exceptions or an exposure limit", server.id, hosts.join(", "))
                };
                ReviewNote::entries(message, [server.id.clone()])
            })
        })
        .collect()
}

/// The selected agents that receive this server's approval rules.
fn approval_agents<'a>(server: &'a super::resolve::Server, selection: &Selection) -> Vec<&'a str> {
    server
        .agents
        .effective
        .iter()
        .filter(|host| {
            selection.agent(host)
                && server
                    .permissions
                    .agents
                    .as_ref()
                    .is_none_or(|ids| ids.contains(host))
        })
        .map(String::as_str)
        .collect()
}

/// Check inherited permission rules against the planned native settings.
/// Retain consulted files so acceptance rechecks the same evidence.
fn inherited_claude_rules(
    effective: &Effective,
    selection: &Selection,
    receipts: &Receipts,
    documents: &BTreeMap<String, Document>,
    inputs: &mut BTreeMap<PathBuf, Option<String>>,
    agent_homes: &BTreeMap<String, PathBuf>,
    deferred: &Deferred<'_>,
) -> Result<Vec<ReviewNote>> {
    use super::{model::Authority, resolve::Activation};
    let root = &effective.snapshot.root;
    if effective.authority.requested != Authority::Hub || !selection.agent("claude") {
        return Ok(Vec::new());
    }
    let servers: Vec<_> = effective
        .servers
        .values()
        .filter(|server| {
            server.activation == Activation::Active
                && selection.server(&server.id)
                && approval_agents(server, selection).contains(&"claude")
        })
        .map(|server| {
            deferred
                .get(&catalog::key(server, "claude"))
                .unwrap_or(server)
        })
        .collect();
    if servers.is_empty() {
        return Ok(Vec::new());
    }
    let owned: BTreeSet<_> = receipts
        .entries
        .values()
        .filter(|receipt| {
            receipt.list && receipt.key.first().is_some_and(|key| key == "permissions")
        })
        .filter_map(|receipt| {
            Some((
                receipt.destination.as_str(),
                receipt.key.get(1)?.as_str(),
                receipt.alias.as_str(),
            ))
        })
        .collect();
    let mut files = match root.scope {
        Scope::Project => vec![
            ".claude/settings.json".to_owned(),
            ".claude/settings.local.json".to_owned(),
        ],
        Scope::User => vec![projection::claude_settings(root, agent_homes)],
    };
    if root.scope == Scope::Project
        && let Some(home) = agent_homes.get("claude")
    {
        files.push(home.join("settings.json").to_string_lossy().into_owned());
    }
    let mut rules = Vec::new();
    for file in files {
        let source = if let Some(document) = documents.get(&file) {
            document.after.as_deref()
        } else {
            inherited_text(inputs, root.path.join(&file))?
        };
        let Some(text) = source else {
            continue;
        };
        let label = if Path::new(&file).is_absolute() {
            "Claude Code user settings"
        } else {
            file.as_str()
        };
        let lists = document::read_permission_lists(text, &["deny", "ask", "allow"])
            .map_err(|error| codec(&error, label))?;
        for (decision, list) in lists {
            rules.extend(
                list.into_iter()
                    .filter(|rule| {
                        rule.starts_with("mcp__")
                            && !owned.contains(&(file.as_str(), decision, rule.as_str()))
                    })
                    .map(|rule| (label.to_owned(), decision, rule)),
            );
        }
    }
    claude_rule_notices(&servers, &rules)
}

fn claude_rule_notices(
    servers: &[&super::resolve::Server],
    rules: &[(String, &str, String)],
) -> Result<Vec<ReviewNote>> {
    use super::model::{Decision, DefaultDecision};

    let mut notes = Vec::new();
    for server in servers {
        let alias = server.alias("claude");
        let bare = format!("mcp__{alias}");
        let prefix = format!("{bare}__");
        for (file, decision, rule) in rules {
            // Claude skips MCP rules with argument constraints in settings files.
            if rule.contains('(') {
                continue;
            }
            let selector = rule.as_str();
            let Some(pattern) = (selector == bare || selector == "mcp__*")
                .then_some("*")
                .or_else(|| selector.strip_prefix(&prefix))
            else {
                continue;
            };
            let default = server.permissions.default.value;
            if *decision == "allow" {
                let bypasses_ask = if pattern.contains('*') {
                    default == DefaultDecision::Ask
                } else {
                    super::permissions::decision(server, pattern) == Decision::Ask
                        && !server.permissions.tools.contains_key(pattern)
                };
                if bypasses_ask {
                    return Err(Error::CapabilityUnavailable(format!(
                        "{} on claude: {file} allows `{selector}` without asking. Narrow that rule or set the intended Hub permission explicitly before setup.",
                        server.id
                    )));
                }
            } else if (pattern.contains('*') && default == DefaultDecision::Allow)
                || server.permissions.tools.iter().any(|(tool, requested)| {
                    requested.value == Decision::Allow && glob(pattern, tool)
                })
                || (!pattern.contains('*')
                    && super::permissions::decision(server, pattern) == Decision::Allow)
            {
                notes.push(ReviewNote::entries(format!(
                    "{}: {file} has a {decision} rule for `{selector}` that takes precedence over Hub Allow", server.id
                ), [server.id.clone()]));
            }
        }
    }
    Ok(notes)
}

/// The catalog key belongs to a real native server entry. Approval lists,
/// hook settings and published skills have their own physical keys.
fn is_server_entry(item: &Desired, root: &Root) -> bool {
    let scope: hosts::Scope = root.scope.into();
    item.entry.key.len() == 1
        && item.surfaces.iter().any(|id| {
            hosts::get(id)
                .and_then(|host| host.file(scope).ok())
                .is_some_and(|file| item.entry.key[0] == file.key)
        })
}

fn permission_catalog_server<'a>(
    effective: &'a Effective,
    selection: &Selection,
    item: &Desired,
) -> Option<&'a super::resolve::Server> {
    use super::model::{Authority, DefaultDecision};
    let server = effective.servers.get(&item.server)?;
    if !is_server_entry(item, &effective.snapshot.root) {
        return None;
    }
    let decisions = effective.authority.requested == Authority::Hub
        && (!server.permissions.tools.is_empty()
            || server.permissions.default.value == DefaultDecision::Allow)
        && server.permissions.agents.as_ref().is_none_or(|agents| {
            agents.iter().any(|id| {
                selection.agent(id)
                    && server.agents.effective.contains(id)
                    && item
                        .catalog_agent
                        .map_or_else(|| item.surfaces.contains(id), |agent| agent == id)
            })
        });
    (decisions || server.exposure.value.tools.is_some()).then_some(server)
}

fn inherited_codex_rules(
    root: &Root,
    desired: &BTreeMap<EntryKey, Desired>,
    inputs: &mut BTreeMap<PathBuf, Option<String>>,
    agent_homes: &BTreeMap<String, PathBuf>,
) -> Result<Vec<ReviewNote>> {
    let Some(home) = agent_homes.get("codex").filter(|path| path.is_absolute()) else {
        return Ok(Vec::new());
    };
    let path = home.join("config.toml");
    if root.scope != Scope::Project || path == root.path.join(".codex/config.toml") {
        return Ok(Vec::new());
    }
    let targets: Vec<_> = desired
        .values()
        .filter(|item| item.entry.key == ["mcp_servers"])
        .collect();
    if targets.is_empty() {
        return Ok(Vec::new());
    }
    let text = files::read(&path, false)?;
    let mut notes = Vec::new();
    if let Some(text) = &text {
        for item in targets {
            let (user, _) =
                document::edit(text, Format::Toml, "mcp_servers", &item.entry.alias, None)
                    .map_err(|error| codec(&error, "Codex user settings"))?;
            if let Some(user) = user {
                notes.extend(
                    super::permissions::codex_inherited(&item.server, &item.value, &user)?
                        .into_iter()
                        .map(|note| ReviewNote::entries(note, [item.server.clone()])),
                );
            }
        }
    }
    inputs.insert(path, text);
    Ok(notes)
}

/// Prepare a candidate for `selection`. Reads sources, receipts and selected
/// destinations once; writes nothing.
pub(crate) fn plan(
    effective: &Effective,
    selection: &Selection,
    adopt: bool,
    environment: &Environment,
) -> Result<Plan> {
    prepare(effective, selection, adopt, Purpose::Setup, environment)
}

/// Publish a native entry for a connection-specific operation. Connection
/// approvals are reviewed through setup and kept as they are here.
pub(crate) fn plan_connection_update(
    effective: &Effective,
    selection: &Selection,
    environment: &Environment,
) -> Result<Plan> {
    prepare(
        effective,
        selection,
        false,
        Purpose::ConnectionUpdate,
        environment,
    )
}

pub(crate) fn plan_repair_hooks(
    effective: &Effective,
    selection: &Selection,
    adopt: bool,
    environment: &Environment,
) -> Result<Plan> {
    prepare(
        effective,
        selection,
        adopt,
        Purpose::RepairHooks,
        environment,
    )
}

/// Prepare the explicit withdrawal of every entry Hub owns at this scope,
/// clearing the agent choice. Writes nothing.
pub(crate) fn removal(effective: &Effective, environment: &Environment) -> Result<Plan> {
    prepare(
        effective,
        &Selection::default(),
        false,
        Purpose::Remove,
        environment,
    )
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Purpose {
    Setup,
    RepairHooks,
    Remove,
    ConnectionUpdate,
}

/// An uncatalogued request cannot grant access. On a fresh setup, publish
/// Ask for those tools and keep the original request in the source for a
/// later review. Missing evidence for existing reviewed grants still refuses.
pub(super) type Deferred<'a> = BTreeMap<catalog::Key<'a>, super::resolve::Server>;

fn defer_uncatalogued_grants<'a>(
    effective: &'a Effective,
    selection: &Selection,
    receipts: &Receipts,
    inputs: &mut BTreeMap<PathBuf, Option<Vec<u8>>>,
    notices: &mut BTreeSet<String>,
    deferred: &mut Vec<Value>,
) -> Result<Deferred<'a>> {
    use super::{
        model::{Authority, Decision, DefaultDecision},
        resolve::Activation,
    };
    if effective.authority.requested != Authority::Hub {
        return Ok(BTreeMap::new());
    }
    let root = &effective.snapshot.root;
    let mut projected = BTreeMap::new();
    for (id, server) in &effective.servers {
        let permissions = &server.permissions;
        let agents = approval_agents(server, selection);
        if server.activation != Activation::Active
            || !selection.server(id)
            || agents.is_empty()
            || !(permissions.default.value == DefaultDecision::Allow
                || permissions
                    .tools
                    .values()
                    .any(|tool| tool.value == Decision::Allow))
            || catalog::standard_hub(root, server)
        {
            continue;
        }
        let mut targets = BTreeMap::<_, Vec<_>>::new();
        for host in agents {
            targets
                .entry(catalog::key(server, host))
                .or_default()
                .push(host);
        }
        for (key @ (_, agent), hosts) in targets {
            // Once this launch has a reviewed grant, missing evidence needs
            // recovery. An unrelated agent's receipt does not block fallback.
            if receipts.entries.values().any(|receipt| {
                receipt.server == *id
                    && receipt.tool_review.is_some()
                    && agent
                        .is_none_or(|host| receipt.surfaces.iter().any(|surface| surface == host))
            }) {
                continue;
            }
            let path = catalog::path_for(root, id, agent);
            let bytes = catalog::read(root, &path)?;
            let missing = bytes.is_none();
            inputs.insert(path, bytes);
            if missing {
                note_deferred_grant(root, server, agent, &hosts, notices, deferred);
                let mut fallback = server.clone();
                let permissions = &mut fallback.permissions;
                if permissions.default.value == DefaultDecision::Allow {
                    permissions.default.value = DefaultDecision::Ask;
                }
                for tool in permissions.tools.values_mut() {
                    if tool.value == Decision::Allow {
                        tool.value = Decision::Ask;
                    }
                }
                projected.insert(key, fallback);
            }
        }
    }
    Ok(projected)
}

fn note_deferred_grant(
    root: &Root,
    server: &super::resolve::Server,
    agent: Option<&str>,
    hosts: &[&str],
    notices: &mut BTreeSet<String>,
    deferred: &mut Vec<Value>,
) {
    use super::model::Decision;
    let id = &server.id;
    let permissions = &server.permissions;
    let allowed: Vec<_> = permissions
        .tools
        .iter()
        .filter(|(_, tool)| tool.value == Decision::Allow)
        .map(|(name, _)| name)
        .collect();
    let recovery = catalog::recovery(root, server, agent);
    let probe = catalog::probeable(root, server);
    notices.insert(format!(
        "{id}: {DEFERRED_NOTICE_PREFIX}{} still ask before each of its tools because Hub has no tool catalog for it. Run `{recovery}`, then run setup again.",
        hosts.join(", ")
    ));
    let mut arguments = if root.scope == Scope::User {
        json!({"server": id, "scope": "user"})
    } else {
        json!({"server": id, "project": root.path, "agent_config": root.path.join(root.config())})
    };
    if let Some(agent) = agent {
        arguments["agent"] = json!(agent);
    }
    deferred.push(json!({
        "server": id,
        "agents": hosts,
        "requested": {
            "default": permissions.default.value,
            "allowed_tools": allowed.iter().take(16).collect::<Vec<_>>(),
            "allowed_tools_total": allowed.len(),
        },
        "published": "ask",
        "reason": "catalog_missing",
        "next": {
            "command": recovery,
            "tool": probe.then_some("mcp_catalog_probe"),
            "arguments": arguments,
        },
    }));
}

#[expect(
    clippy::too_many_lines,
    reason = "The ownership table is applied in one pass over every affected entry"
)]
fn prepare(
    effective: &Effective,
    selection: &Selection,
    adopt: bool,
    purpose: Purpose,
    environment: &Environment,
) -> Result<Plan> {
    let remove = purpose == Purpose::Remove;
    let repair_hooks = purpose == Purpose::RepairHooks;
    let root = effective.snapshot.root.clone();
    unresolved(&root)?;
    // Without chosen agents nothing is wanted, so every owned entry would be
    // withdrawn; only an explicit removal plans that.
    if effective.snapshot.agents.is_empty() && !remove {
        return Err(Error::SelectionEmpty(
            "No agents are set up in this checkout; run `hub setup` to choose them".into(),
        ));
    }
    let (receipts_before, receipts) = state::receipts(&root)?;
    let mut catalog_inputs = BTreeMap::new();
    let mut permission_notices = BTreeSet::new();
    let mut deferred_allowances = Vec::new();
    let deferred = if remove {
        BTreeMap::new()
    } else {
        defer_uncatalogued_grants(
            effective,
            selection,
            &receipts,
            &mut catalog_inputs,
            &mut permission_notices,
            &mut deferred_allowances,
        )?
    };
    // A personal baseline has no project, so its logins are user-scoped.
    let bridge_ids_before =
        if root.scope == Scope::Project && !remove && needs_project_bridge(effective) {
            Some(bridge_ids(&root, &receipts)?)
        } else {
            None
        };
    let (bridge, bridge_project_before) = if bridge_ids_before.is_some() {
        credentials::default_project(effective, &receipts)?
    } else {
        (None, None)
    };
    // Native files are the developer's own: each receives the complete
    // effective configuration, local overrides included.
    let mut desired = if remove {
        BTreeMap::new()
    } else {
        projection::project(
            effective,
            selection,
            bridge.as_deref(),
            &environment.agent_homes,
            environment.auth_settings.as_deref(),
            &deferred,
        )?
    };
    if !remove {
        for item in super::skills::project(effective, selection, &environment.agent_homes)? {
            if desired.insert(item.entry.clone(), item).is_some() {
                return Err(Error::OwnershipConflict(
                    "Conflicting skill destinations".into(),
                ));
            }
        }
    }

    files::admit_paths(&root, &desired, &receipts)?;
    let mut inherited_inputs = BTreeMap::new();
    if purpose == Purpose::ConnectionUpdate {
        desired.retain(|key, _| !key.is_claude_connection_approval());
    } else if desired.keys().any(EntryKey::is_claude_connection_approval) {
        let rejected =
            claude_approvals::rejections(&root, &mut inherited_inputs, &environment.agent_homes)?;
        desired.retain(|key, _| {
            !key.is_claude_connection_approval() || !rejected.contains(&key.alias)
        });
    }

    // Owned entries the selection covers but no longer wants are withdrawn,
    // in the file and format their receipt recorded.
    let operation = bridge::new_project_id().map_err(Error::Other)?;
    let mut documents: BTreeMap<String, Document> = BTreeMap::new();
    let mut receipts_after = receipts.clone();
    let mut effects = Vec::new();
    let mut rows = Vec::new();
    let mut conflicts = Vec::new();
    let mut missing_hook_files = BTreeSet::new();
    let mut missing_hook_count = 0;
    let mut requires_confirmation = remove;
    let mut hooks_changed = false;
    let mut approvals_changed = false;
    let mut tool_reviews = BTreeMap::new();
    let mut managed_evidence = BTreeMap::new();
    let mut allowance_servers = BTreeSet::new();
    for item in desired.values() {
        claude_approvals::check_catalog_launch(item, &receipts)?;
        let Some(server) = permission_catalog_server(effective, selection, item) else {
            continue;
        };
        let key @ (id, agent) = (server.id.as_str(), item.catalog_agent);
        if tool_reviews.contains_key(&key) {
            continue;
        }
        let relative = catalog::path_for(&root, id, agent);
        if !catalog_inputs.contains_key(&relative) {
            let bytes = catalog::read(&root, &relative)?;
            catalog_inputs.insert(relative.clone(), bytes);
        }
        let bytes = &catalog_inputs[&relative];
        let evidence = if let Some(bytes) = &bytes {
            Some(catalog::decode(bytes)?)
        } else {
            catalog::bundled(&root, server)?
        };
        let review = if let Some(evidence) = evidence {
            let names = evidence.decisions(&root, server, agent)?;
            let encoded = serde_json::to_vec(&names).map_err(|error| Error::Other(error.into()))?;
            if agent.is_none() {
                managed_evidence.insert(server.id.clone(), names);
            }
            Some(crate::interface::hash::digest(&encoded))
        } else {
            if !deferred.contains_key(&key) || !server.permissions.tools.is_empty() {
                permission_notices.insert(format!(
                    "{}: tool decisions have no recorded MCP catalog",
                    catalog::target_name(server, agent)
                ));
            }
            None
        };
        tool_reviews.insert(key, review);
    }
    let managed = managed::bind(
        effective,
        &mut desired,
        &receipts,
        &managed_evidence,
        &operation,
        &mut catalog_inputs,
        &mut permission_notices,
    )?;
    requires_confirmation |= managed.review;
    approvals_changed |= managed.review;
    for (key, item) in &desired {
        if !is_server_entry(item, &root) {
            continue;
        }
        let server = &effective.servers[&item.server];
        if server
            .connection
            .route()
            .is_some_and(|route| route.start == super::model::RouteStart::OnCall)
            && receipts.entries.get(&key.id()).is_none_or(|receipt| {
                receipt.identity != item.identity || receipt.value["url"] != item.value["url"]
            })
        {
            requires_confirmation = true;
            approvals_changed = true;
            permission_notices.insert(format!(
                "{}: a tool call may start its workspace target and dependencies",
                server.id
            ));
        }
    }

    let mut keys: BTreeMap<EntryKey, (Format, Option<&Desired>, Option<&Receipt>)> =
        BTreeMap::new();
    for (key, item) in &desired {
        keys.insert(
            key.clone(),
            (item.format, Some(item), receipts.entries.get(&key.id())),
        );
    }
    let selected_receipt = |receipt: &Receipt| {
        selection.server(&receipt.server) && receipt.surfaces.iter().any(|s| selection.agent(s))
    };
    for receipt in receipts.entries.values() {
        let key = EntryKey {
            destination: receipt.destination.clone(),
            key: receipt.key.clone(),
            alias: receipt.alias.clone(),
            list: receipt.list,
        };
        if keys.contains_key(&key)
            || (!key.is_claude_connection_approval() && !selected_receipt(receipt))
        {
            continue;
        }
        keys.insert(key, (receipt.format, None, Some(receipt)));
    }
    // Establish registration ownership before considering per-alias approvals.
    let (approvals, registrations): (Vec<_>, Vec<_>) = keys
        .iter()
        .partition(|(key, _)| key.is_claude_connection_approval());
    for (key, (format, item, receipt)) in registrations.into_iter().chain(approvals) {
        let connection_approval = key.is_claude_connection_approval();
        let registered = |entries: &Receipts, server: &str| {
            claude_approvals::registration(entries, &key.alias)
                .is_some_and(|registration| registration.server == server)
        };
        // Claude and Copilot can share the same registration. An operation
        // that removes it also withdraws its approval, even outside the
        // operation's host selection. Only setup can add a new approval.
        if connection_approval
            && let Some(receipt) = receipt
            && (purpose == Purpose::ConnectionUpdate || !selected_receipt(receipt))
            && (!registered(&receipts, &receipt.server)
                || registered(&receipts_after, &receipt.server))
        {
            continue;
        }
        let item =
            item.filter(|item| !connection_approval || registered(&receipts_after, &item.server));
        if item.is_none() && receipt.is_none() {
            continue;
        }
        let mut tool_review = None;
        if let Some(item) = item
            && let Some(server) = permission_catalog_server(effective, selection, item)
        {
            let agent = item.catalog_agent;
            let target = catalog::target_name(server, agent);
            tool_review.clone_from(&tool_reviews[&item.catalog_key()]);
            let before = receipt.and_then(|receipt| receipt.tool_review.as_ref());
            if before.is_some() && tool_review.is_none() {
                let legacy = catalog::path(&root, &server.id);
                if agent.is_some()
                    && mcp_project::checked(&root.path, &legacy)
                        .is_ok_and(|path| path.symlink_metadata().is_ok_and(|meta| meta.is_file()))
                {
                    // The unscoped file has no agent provenance. Identify it
                    // for recovery without reading it into any review.
                    let missing: BTreeSet<_> = keys
                        .values()
                        .filter_map(|(_, candidate, prior)| {
                            let candidate = (*candidate)?;
                            let agent = candidate.catalog_agent?;
                            (candidate.server == server.id
                                && prior.is_some_and(|prior| prior.tool_review.is_some())
                                && tool_reviews
                                    .get(&candidate.catalog_key())
                                    .is_some_and(Option::is_none))
                            .then_some(agent)
                        })
                        .collect();
                    let commands = missing
                        .into_iter()
                        .map(|agent| format!("`{}`", catalog::recovery(&root, server, Some(agent))))
                        .collect::<Vec<_>>()
                        .join(", ");
                    return Err(Error::Stale(format!(
                        "{}: the legacy unscoped catalog {} is ineligible for agent-specific review. Record the missing catalogs with {commands}, then run setup again.",
                        server.id,
                        legacy.display()
                    )));
                }
                return Err(Error::Stale(format!(
                    "{target}: the reviewed tool catalog is missing; record it again with `{}`",
                    catalog::recovery(&root, server, agent)
                )));
            }
            if tool_review
                .as_ref()
                .is_some_and(|review| Some(review) != before)
            {
                requires_confirmation = true;
                approvals_changed = true;
                permission_notices.insert(format!(
                    "{target}: tool decisions use the updated MCP catalog"
                ));
            }
        }
        if !documents.contains_key(&key.destination) {
            let path = root.path.join(&key.destination);
            let before = match inherited_inputs.remove(&path) {
                Some(before) => before,
                None => files::read(&path, key.key.is_empty())?,
            };
            documents.insert(
                key.destination.clone(),
                Document {
                    after: before.clone(),
                    path,
                    whole: key.key.is_empty(),
                    format: *format,
                    before,
                },
            );
        }
        let document = documents.get_mut(&key.destination).expect("inserted above");
        if document.whole != key.key.is_empty() {
            return Err(Error::OwnershipConflict(
                "A native destination has both file and entry owners".into(),
            ));
        }
        if item.is_some_and(|item| item.surfaces.iter().any(|host| host == "opencode"))
            && let Some(before) = document.before.as_deref()
            && hosts::opencode_v2_file(before, *format)
                .map_err(|error| codec(&error, &key.destination))?
        {
            return Err(Error::CapabilityUnavailable(
                hosts::OPENCODE_V2_REFUSAL.into(),
            ));
        }
        let current = observed(
            document.before.as_deref(),
            *format,
            &key.key,
            &key.alias,
            key.list,
            &key.destination,
        )?;
        let owned = receipt.map(|receipt| &receipt.value);
        let wanted = item.map(|item| &item.value);
        let mut action = match (wanted, current.as_ref()) {
            (Some(wanted), Some(current))
                if files::same(document.whole, Some(wanted), Some(current)) =>
            {
                match owned {
                    Some(owned) if files::same(document.whole, Some(owned), Some(wanted)) => {
                        Action::Unchanged
                    }
                    Some(_) => Action::Adopt,
                    None if adopt => Action::Adopt,
                    None => Action::ExactMatchUnowned,
                }
            }
            (Some(_), None) => match owned {
                None => Action::Add,
                Some(_) if adopt => Action::Add,
                Some(_) => {
                    if key.list && key.key.first().is_some_and(|key| key == "hooks") {
                        missing_hook_files.insert(key.destination.as_str());
                        missing_hook_count += 1;
                    } else if connection_approval {
                        // A missing entry is ambiguous until the user
                        // reviews restoration or records a rejection.
                        conflicts.push(format!(
                            "Hub-owned Claude Code approval `{0}` is missing from {1}. Rerun with `--adopt` to restore it, or add `{0}` to `disabledMcpjsonServers` in that file to record a rejection",
                            key.alias, key.destination
                        ));
                    } else {
                        conflicts.push(format!(
                            "{} in {} was published by Hub and removed outside Hub; rerun with --adopt to recreate it",
                            key.alias, key.destination
                        ));
                    }
                    continue;
                }
            },
            (Some(_), Some(current)) => {
                if owned == Some(current)
                    || (adopt
                        && item.is_some_and(|item| credentials::explicit(effective, &item.server))
                        && owned.is_some_and(|owned| credentials::identity_drift(owned, current)))
                {
                    Action::Update
                } else {
                    conflicts.push(format!(
                        "{} in {} differs from Hub's records and the desired value; it is preserved",
                        key.alias, key.destination
                    ));
                    continue;
                }
            }
            (None, None) => Action::Forget,
            (None, Some(current)) => {
                if owned == Some(current) {
                    Action::Remove
                } else {
                    conflicts.push(format!(
                        "{} in {} was edited after Hub published it; withdraw it by hand or restore Hub's value",
                        key.alias, key.destination
                    ));
                    continue;
                }
            }
        };
        if document.whole
            && item.is_some_and(|item| item.review.is_some())
            && matches!(action, Action::Unchanged | Action::Adopt)
            && files::needs_owner_only(&document.path)?
        {
            action = Action::Update;
        }
        let permission_entry = key.key.first().is_some_and(|part| part == "permissions");
        let allows = permission_entry && key.key.last().is_some_and(|key| key == "allow");
        let changed_identity = item
            .zip(*receipt)
            .is_some_and(|(item, receipt)| item.identity != receipt.identity);
        let grant = action != Action::ExactMatchUnowned
            && (action.changes() || changed_identity)
            && wanted.is_some_and(|wanted| {
                allows
                    || approval_increases(
                        if changed_identity {
                            None
                        } else {
                            current.as_ref()
                        },
                        wanted,
                    )
            });
        if grant && let Some(item) = item {
            if tool_reviews
                .get(&item.catalog_key())
                .is_none_or(Option::is_none)
            {
                let server = &effective.servers[&item.server];
                let agent = item.catalog_agent;
                return Err(Error::CapabilityUnavailable(format!(
                    "{}: new tool allowances need a complete recorded catalog. Run `{}`, or use Ask for now.",
                    catalog::target_name(server, agent),
                    catalog::recovery(&root, server, agent)
                )));
            }
            allowance_servers.insert(item.server.as_str());
        }
        if action.changes() {
            let hook = key.key.iter().any(|part| part == "hooks")
                || item.is_some_and(|item| item.hook_template.is_some())
                || Path::new(&key.destination)
                    .file_name()
                    .is_some_and(|name| name == "hooks.json");
            hooks_changed |= hook;
            let approval = grant
                || (permission_entry && !allows && wanted.is_none())
                || wanted.is_some_and(|wanted| native_permission_change(current.as_ref(), wanted));
            approvals_changed |= approval || permission_entry;
            requires_confirmation |= hook
                || approval
                || (action == Action::Add && connection_approval)
                || (matches!(action, Action::Remove) && !permission_entry)
                || (!permission_entry
                    && item.is_some_and(|item| {
                        receipt.is_none_or(|receipt| receipt.identity != item.identity)
                    }));
        }
        if action.writes() {
            document.after = if document.whole {
                wanted.map(Value::to_string)
            } else {
                Some(written(
                    document
                        .after
                        .as_deref()
                        .unwrap_or_else(|| empty_document(*format)),
                    *format,
                    &key.key,
                    &key.alias,
                    key.list,
                    wanted,
                    &key.destination,
                )?)
            };
            effects.push(Effect {
                owner_only: document.whole && item.is_some_and(|item| item.review.is_some()),
                bundle_root: item
                    .and_then(|item| item.bundle_root.clone())
                    .or_else(|| receipt.and_then(|receipt| receipt.bundle_root.clone())),
                destination: key.destination.clone(),
                key: key.key.clone(),
                alias: key.alias.clone(),
                list: key.list,
                format: *format,
                retired_private: state::RetiredPrivate,
                before: current.clone(),
                desired: wanted.cloned(),
                done: false,
            });
        }
        match (item, action) {
            (_, Action::ExactMatchUnowned) => {}
            (None, _) => {
                receipts_after.entries.remove(&key.id());
            }
            (Some(item), _) => {
                let next = Receipt {
                    bundle_root: item.bundle_root.clone(),
                    destination: key.destination.clone(),
                    format: *format,
                    key: key.key.clone(),
                    alias: key.alias.clone(),
                    list: key.list,
                    retired_private: state::RetiredPrivate,
                    server: item.server.clone(),
                    surfaces: item.surfaces.clone(),
                    value: files::retained(document.whole, &item.value),
                    identity: item.identity.clone(),
                    catalog: hosts::REVISION.into(),
                    tool_review,
                    managed_grant: managed.grants.get(key).cloned(),
                    operation: operation.clone(),
                };
                let keep = receipt.is_some_and(|r| {
                    r.value == next.value
                        && r.bundle_root == next.bundle_root
                        && r.identity == next.identity
                        && r.surfaces == next.surfaces
                        && r.tool_review == next.tool_review
                        && r.managed_grant == next.managed_grant
                });
                if !keep {
                    receipts_after.entries.insert(key.id(), next);
                }
            }
        }
        rows.push(Row {
            action,
            server: item.map_or_else(
                || receipt.map_or_default(|r| r.server.clone()),
                |item| item.server.clone(),
            ),
            destination: key.destination.clone(),
            alias: key.alias.clone(),
            surfaces: item.map_or_else(
                || receipt.map_or_default(|r| r.surfaces.clone()),
                |item| item.surfaces.clone(),
            ),
            private: item.is_some_and(|item| item.review.is_some()),
            connection_approval,
            entry: item.map(|item| {
                item.review.clone().unwrap_or_else(|| {
                    if document.whole {
                        files::review(&item.value)
                    } else {
                        item.value.clone()
                    }
                })
            }),
        });
    }
    if missing_hook_count != 0 {
        let error = Error::OwnedHooksRemoved {
            count: missing_hook_count,
            destinations: missing_hook_files
                .into_iter()
                .collect::<Vec<_>>()
                .join(", "),
            root: root.path.clone(),
        };
        if conflicts.is_empty() {
            return Err(error);
        }
        conflicts.push(error.to_string());
    }
    if !conflicts.is_empty() {
        return Err(Error::OwnershipConflict(conflicts.join("; ")));
    }
    let before_repair = effects.len();
    let hook_notes = if remove {
        Vec::new()
    } else {
        hooks::reconcile(
            effective,
            &desired,
            &mut documents,
            &mut effects,
            &mut rows,
            repair_hooks,
        )?
    };
    if effects.len() != before_repair {
        hooks_changed = true;
        requires_confirmation = true;
    }
    let approved_workspace_digest = receipts.approved_workspace_digest()?;
    let workspace_approved_before = approved_workspace_digest.is_some();
    // The choice is recorded with the receipts, so it changes exactly when a
    // publication is applied.
    if remove {
        receipts_after.agents.clear();
        receipts_after.workspace_approval = None;
    } else {
        receipts_after.agents.clone_from(&effective.snapshot.agents);
        if let Some(digest) = approved_workspace_digest {
            // Keep a legacy approval tied to the content it approved, even
            // after this publication changes its receipts.
            receipts_after.workspace_approval = Some(digest);
        }
    }
    if rows.is_empty() && receipts_after.agents == receipts.agents {
        return Err(Error::SelectionEmpty(if remove {
            "Hub has written no agent entries here and no agents are set up; nothing to remove"
                .into()
        } else {
            format!(
                "Nothing to publish or withdraw for this selection; add sources under {} or {}, or choose other agents with `hub setup`",
                root.mcp(layout::Layer::Shared).display(),
                root.skills(layout::Layer::Shared).display()
            )
        }));
    }
    let receipts_changed =
        receipts_after.entries != receipts.entries || receipts_after.agents != receipts.agents;
    let sequence = state::next_sequence(&root, receipts.next_sequence)?;
    receipts_after.next_sequence = sequence.checked_add(1).ok_or_else(|| {
        Error::RecoveryRequired(
            "Publication sequence is exhausted; inspect the state folder".into(),
        )
    })?;
    let unreconciled_hooks = if repair_hooks {
        BTreeSet::new()
    } else {
        hook_notes
            .iter()
            .flat_map(|note| note.entries.iter().flatten())
            .cloned()
            .collect()
    };
    let mut notes = hook_notes;
    let opencode_shield = desired.values().any(|item| {
        item.server == "shield"
            && item.surfaces.iter().any(|host| host == "opencode")
            && item.entry.key == ["mcp"]
    });
    let mut enforcement_notices = Vec::new();
    if !remove && effective.authority.requested == super::model::Authority::Shield {
        let message = "Shield is the requested permission authority. Hub leaves tool approvals to Shield and reports enforcement as unverified. Check the target project with `shield status` and `shield doctor`.";
        notes.push(ReviewNote::publication(message.into()));
        enforcement_notices.push(message);
    }
    if !remove && opencode_shield {
        let message = "OpenCode: Hub publishes Shield's MCP connection only; it does not install or verify Shield's enforcement plugin. Review Shield mcp_setup_preview, then mcp_setup with agents: [opencode] to install the plugin while preserving a matching MCP entry. Restart OpenCode and check Shield diagnostics; MCP access alone does not enforce tool calls.";
        notes.push(ReviewNote::entries(message.into(), ["shield".to_owned()]));
        enforcement_notices.push(message);
    }
    if documents
        .values()
        .any(|d| d.format == Format::Yaml && d.before != d.after)
    {
        notes.push(ReviewNote::publication("YAML destinations are rewritten as equivalent JSON; comments and formatting are not retained".into()));
    }
    let mut entry_notes: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for item in desired.values() {
        for note in &item.notes {
            entry_notes
                .entry(note.clone())
                .or_default()
                .insert(item.server.clone());
        }
    }
    notes.extend(
        entry_notes
            .into_iter()
            .map(|(message, entries)| ReviewNote::entries(message, entries)),
    );
    let bridge_servers: BTreeSet<_> = desired
        .values()
        .filter(|item| BridgeArgs::from_entry(&item.value).is_some())
        .map(|item| item.server.clone())
        .collect();
    if !bridge_servers.is_empty() {
        notes.push(ReviewNote::entries(
            "Hub-owned logins: log in through one agent (`codex mcp login SERVER`, or /mcp in Claude Code); other same-user agents reuse the project's login by default; native mode requires a local login per agent"
                .into(),
            bridge_servers,
        ));
    }
    let written_surfaces: BTreeSet<&str> = rows
        .iter()
        .filter(|row| row.action.writes())
        .flat_map(|row| row.surfaces.iter().map(String::as_str))
        .collect();
    let scope: hosts::Scope = root.scope.into();
    let host_notes: BTreeSet<_> = written_surfaces
        .into_iter()
        .flat_map(|id| {
            [
                hosts::get(id).and_then(|surface| surface.version_requirement(scope)),
                (scope == hosts::Scope::Project)
                    .then(|| hosts::project_note(id))
                    .flatten(),
            ]
            .into_iter()
            .flatten()
        })
        .collect();
    for note in host_notes {
        notes.push(ReviewNote::publication(note.into()));
    }
    let mut named_allowances = BTreeMap::new();
    if !remove {
        for id in allowance_servers {
            let server = &effective.servers[id];
            if server.permissions.default.value != super::model::DefaultDecision::Allow {
                let count = server
                    .permissions
                    .tools
                    .values()
                    .filter(|tool| tool.value == super::model::Decision::Allow)
                    .count();
                named_allowances.insert(id.to_owned(), count);
            }
        }
        let whole = whole_server_approvals(effective, selection, &deferred);
        permission_notices.extend(whole.iter().map(|note| note.message.clone()));
        notes.extend(whole);
        let mut inherited = inherited_claude_rules(
            effective,
            selection,
            &receipts_after,
            &documents,
            &mut inherited_inputs,
            &environment.agent_homes,
            &deferred,
        )?;
        inherited.extend(inherited_codex_rules(
            &root,
            &desired,
            &mut inherited_inputs,
            &environment.agent_homes,
        )?);
        permission_notices.extend(inherited.iter().map(|note| note.message.clone()));
        notes.extend(inherited);
    }
    if rows.iter().any(|row| row.private) {
        let message = format!(
            "Entries marked private include your local overrides from {}; their values are not shown",
            root.local().display()
        );
        notes.push(ReviewNote::entries(
            message,
            rows.iter()
                .filter(|row| row.private)
                .map(|row| row.server.clone())
                .collect::<BTreeSet<_>>(),
        ));
    }
    let skipped: Vec<String> = effective
        .servers
        .values()
        .filter(|server| {
            !remove
                && server.activation == super::resolve::Activation::SelectionEmpty
                && selection.server(&server.id)
        })
        .map(|server| format!("{} ({})", server.id, server.agents.excluded.join(", ")))
        .collect();
    if !skipped.is_empty() {
        notes.push(ReviewNote::entries(
            format!(
                "Not published, because none of their agents is set up here: {}",
                skipped.join(", ")
            ),
            [],
        ));
    }
    for (id, skill) in &effective.skills {
        if skill.manifest.enabled
            && skill.manifest.agents.as_ref().is_some_and(|agents| {
                !effective
                    .snapshot
                    .agents
                    .iter()
                    .any(|host| agents.contains(host))
            })
        {
            notes.push(ReviewNote::entries(
                format!("Skill {id} is excluded from every chosen agent by its agents restriction"),
                [format!("skill:{id}")],
            ));
        }
    }
    notes.push(ReviewNote::publication(
        "Reload or restart affected agents; a file write does not establish a live connection"
            .into(),
    ));
    let plan = Plan {
        root,
        snapshot: effective.snapshot.clone(),
        receipts_before,
        bridge_ids_before,
        bridge_project_before,
        confirmation: Confirmation {
            required: requires_confirmation,
            hooks: hooks_changed,
            approvals: approvals_changed,
        },
        workspace_approved_before,
        receipts_after,
        receipts_changed,
        documents,
        inherited_inputs,
        catalog_inputs,
        effects,
        operation,
        sequence,
        rows,
        notes,
        permission_notices,
        named_allowances,
        unreconciled_hooks,
        extra: serde_json::Map::from_iter([
            ("enforcement_notices".into(), json!(enforcement_notices)),
            (
                "deferred_allowances_total".into(),
                json!(deferred_allowances.len()),
            ),
            (
                "deferred_allowances".into(),
                json!(deferred_allowances.into_iter().take(16).collect::<Vec<_>>()),
            ),
        ]),
    };
    state::admit(&plan.accepted())?;
    Ok(plan)
}

impl Plan {
    /// Include future managed checkouts in the normal project setup review.
    pub(super) fn approve_workspaces(&mut self) -> Result<()> {
        if self.workspace_approved_before && !self.receipts_changed {
            return Ok(());
        }
        if !self.workspace_approved_before {
            self.confirmation.required = true;
        }
        if self.confirmation.required {
            self.set("approve_managed_workspaces", json!(true));
        }
        self.receipts_after.workspace_approval = Some(self.receipts_after.workspace_digest()?);
        self.receipts_changed = true;
        state::admit(&self.accepted())
    }

    /// Recheck the prepared inputs before onboarding effects, and again under
    /// publication locks immediately before native writes.
    pub(crate) fn validate(&self, marker: Option<&str>) -> Result<()> {
        self.snapshot.revalidate_with_marker(marker)?;
        self.validate_destinations()
    }

    fn validate_destinations(&self) -> Result<()> {
        for (path, before) in &self.inherited_inputs {
            if files::read(path, false)? != *before {
                return Err(Error::Stale(
                    "Native settings changed after review; review setup again".into(),
                ));
            }
        }
        for (path, before) in &self.catalog_inputs {
            if catalog::read(&self.root, path)? != *before {
                return Err(Error::Stale(
                    "The MCP tool catalog changed after review; review setup again".into(),
                ));
            }
        }
        unresolved(&self.root)?;
        let (receipts_bytes, receipts) = state::receipts(&self.root)?;
        if receipts_bytes != self.receipts_before {
            return Err(Error::Stale(
                "Publication receipts changed after review; review again".into(),
            ));
        }
        if let Some(before) = &self.bridge_ids_before
            && bridge_ids(&self.root, &receipts)? != *before
        {
            return Err(Error::Stale(
                "Project bridge identity changed after review; review again".into(),
            ));
        }
        if let Some(evidence) = &self.bridge_project_before {
            let project = &evidence.root;
            if let Some(snapshot) = &evidence.snapshot {
                snapshot.revalidate()?;
            }
            let linked = crate::workspaces::project::linked(&self.root.path)
                .map_err(|error| Error::Other(anyhow::anyhow!("{}", error.message)))?;
            let (_, receipts) = state::receipts(project)?;
            if linked.as_ref() != Some(&project.path)
                || bridge_ids(project, &receipts)? != evidence.ids
            {
                return Err(Error::Stale(
                    "The linked project's bridge identity changed after review; review again"
                        .into(),
                ));
            }
        }
        for (name, document) in &self.documents {
            if files::read(&document.path, document.whole)? != document.before {
                return Err(Error::Stale(format!(
                    "{name} changed after review; review again"
                )));
            }
        }
        Ok(())
    }
    pub(crate) fn requires_confirmation(&self) -> bool {
        self.confirmation.required
    }

    pub(super) fn changes_permissions(&self) -> bool {
        self.confirmation.approvals && self.confirmation.required
    }

    /// The review's `hooks_changed` or `approvals_changed`.
    pub(crate) fn changes_hooks_or_approvals(&self) -> bool {
        self.confirmation.hooks || self.confirmation.approvals
    }
    fn accepted(&self) -> Operation {
        Operation {
            schema_version: 1,
            id: self.operation.clone(),
            sequence: self.sequence,
            state: OperationState::Accepted,
            catalog: hosts::REVISION.into(),
            sources: self.snapshot.digest(),
            effects: self.effects.clone(),
            source_edit: None,
            receipts: self.receipts_after.clone(),
            failure: None,
        }
    }
    pub(crate) fn review(&self) -> Value {
        self.report(false)
    }

    fn report(&self, applied: bool) -> Value {
        let notes: Vec<_> = self
            .notes
            .iter()
            .map(|note| note.message.as_str())
            .collect();
        let mut permission_notices = self.permission_notices.clone();
        permission_notices.extend(self.named_allowances.iter().map(|(id, count)| {
            let tools = if *count == 1 { "tool" } else { "tools" };
            if applied {
                format!("{id}: Allow configured for {count} named {tools} in agent settings")
            } else {
                format!("{id}: confirm Allow for {count} named {tools}")
            }
        }));
        let mut review = json!({
            "root": self.root.path.to_string_lossy(),
            "scope": self.root.scope,
            "sources": self.root.sources_view(),
            "agents": self.receipts_after.agents,
            "local_layer": if self.snapshot.local_layer { "present" } else { "absent" },
            "catalog": hosts::REVISION,
            "entries": self.rows,
            "files": self.documents.iter().filter(|(_, d)| d.before != d.after).map(|(path, _)| path).collect::<Vec<_>>(),
            "notes": notes,
            "hook_reconciliation_required": !self.unreconciled_hooks.is_empty(),
            "applied": applied,
            "hooks_changed": self.confirmation.hooks,
            "approvals_changed": self.confirmation.approvals,
            "permission_notices": permission_notices,
        });
        for (key, value) in &self.extra {
            review[key] = value.clone();
        }
        review
    }

    /// Adds a review note, such as where the agents came from.
    pub(crate) fn note(&mut self, note: String) {
        self.notes.push(ReviewNote::publication(note));
    }

    /// Journal this plan as accepted without writing, as if the process
    /// stopped before its first effect.
    #[cfg(test)]
    pub(crate) fn interrupt(&self) -> String {
        let operation = self.accepted();
        state::save(&self.root, &operation).expect("journal the accepted plan");
        operation.id
    }

    /// Adds a review field, such as `agent_choice` or `agents_skipped`.
    pub(crate) fn set(&mut self, key: &str, value: Value) {
        self.extra.insert(key.into(), value);
    }

    /// Whether applying changes anything.
    pub(crate) fn changes(&self) -> bool {
        !self.effects.is_empty() || self.receipts_changed
    }

    /// Apply after the caller's confirmation. Locks, revalidates, journals,
    /// writes and verifies; an interruption leaves a repairable operation.
    pub(crate) fn apply(self, environment: &Environment) -> Result<Value> {
        self.apply_holding(environment, None)
    }

    /// Apply while the caller already holds the project locks.
    pub(crate) fn apply_holding(
        self,
        environment: &Environment,
        held: Option<Held<'_>>,
    ) -> Result<Value> {
        self.apply_reviewed(environment, held, None)
    }

    /// Publish a reviewed change to one existing source and its native outputs.
    /// The prospective snapshot is already projected into this plan.
    pub(crate) fn apply_source_edit(
        self,
        environment: &Environment,
        previous: &Snapshot,
        source: &Path,
    ) -> Result<Value> {
        self.apply_reviewed(environment, None, Some((previous, source)))
    }

    pub(crate) fn validate_source_edit(&self, previous: &Snapshot) -> Result<()> {
        previous.revalidate()?;
        self.validate_destinations()
    }

    fn apply_reviewed(
        self,
        environment: &Environment,
        held: Option<Held<'_>>,
        edit: Option<(&Snapshot, &Path)>,
    ) -> Result<Value> {
        let mut review = self.report(true);
        if !self.changes() && edit.is_none() {
            return Ok(review);
        }
        let source = edit.map(|(_, source)| self.root.path.join(source));
        let catalogs: Vec<_> = self
            .catalog_inputs
            .keys()
            .map(|path| self.root.path.join(path))
            .collect();
        let _locks = lock(
            &self.root,
            self.documents
                .values()
                .map(|d| d.path.as_path())
                .chain(self.inherited_inputs.keys().map(PathBuf::as_path))
                .chain(catalogs.iter().map(PathBuf::as_path))
                .chain(source.as_deref()),
            environment,
            held.is_some(),
        )?;
        let mut operation = self.accepted();
        if let Some((previous, relative)) = edit {
            self.validate_source_edit(previous)?;
            operation.source_edit = Some(self.source_edit(previous, relative)?);
            state::admit(&operation)?;
        } else {
            self.validate(None)?;
        }
        state::save(&self.root, &operation)?;
        let outcome = (|| -> Result<()> {
            if let Some(source) = &operation.source_edit {
                source.apply(&self.root)?;
                #[cfg(test)]
                tests::after_source_write();
                self.snapshot.revalidate_with_marker(None)?;
            }
            if operation.effects.iter().any(claude_approvals::is_approval) {
                // Follow the same ordering as recovery when approval and
                // registration effects share a transaction.
                replay_effects(
                    &self.root,
                    &mut operation,
                    environment,
                    Some(&self.documents),
                )?;
            } else {
                let groups = effect_groups(&operation.effects);
                for (name, document) in &self.documents {
                    let indices = groups
                        .get(&(EffectOrder::Native, name.clone()))
                        .map_or(&[][..], Vec::as_slice);
                    let owner_only = indices
                        .iter()
                        .any(|&index| operation.effects[index].owner_only);
                    if document.before == document.after && !owner_only {
                        continue;
                    }
                    files::write(
                        &document.path,
                        document.whole,
                        document.after.as_deref(),
                        document.before.as_deref(),
                        owner_only,
                    )?;
                    for &index in indices {
                        operation.effects[index].done = true;
                    }
                    state::save(&self.root, &operation)?;
                }
            }
            files::prune(&self.root, &operation.effects)?;
            verify(&self.root, &operation)
        })();
        finish(&self.root, &mut operation, outcome)?;
        review["operation"] = json!(operation.id);
        Ok(review)
    }

    fn source_edit(&self, previous: &Snapshot, relative: &Path) -> Result<SourceEdit> {
        let find = |snapshot: &Snapshot| {
            snapshot
                .files()
                .find(|source| source.path == relative)
                .map(|source| source.bytes.clone())
                .ok_or_else(|| {
                    Error::Stale(
                        "The selected source is no longer part of the reviewed configuration"
                            .into(),
                    )
                })
                .and_then(|bytes| {
                    String::from_utf8(bytes).map_err(|error| Error::Other(error.into()))
                })
        };
        let edit = SourceEdit {
            relative: relative.to_owned(),
            before: find(previous)?,
            after: find(&self.snapshot)?,
        };
        edit.path(&self.root)?;
        Ok(edit)
    }
}

#[derive(PartialOrd, Ord, PartialEq, Eq)]
enum EffectOrder {
    WithdrawConnectionApproval,
    Native,
    AddConnectionApproval,
}

fn effect_groups(effects: &[Effect]) -> BTreeMap<(EffectOrder, String), Vec<usize>> {
    let mut groups = BTreeMap::<_, Vec<_>>::new();
    for (index, effect) in effects.iter().enumerate() {
        let order = if !claude_approvals::is_approval(effect) {
            EffectOrder::Native
        } else if effect.desired.is_none() {
            EffectOrder::WithdrawConnectionApproval
        } else {
            EffectOrder::AddConnectionApproval
        };
        groups
            .entry((order, effect.destination.clone()))
            .or_default()
            .push(index);
    }
    groups
}

/// Proof that the caller holds the project's entries lock and write lease.
#[derive(Clone, Copy)]
#[expect(
    dead_code,
    reason = "The borrows prove the locks stay held; they are never read"
)]
pub(crate) struct Held<'a> {
    pub(crate) entries: &'a mcp_project::EntriesLock,
    pub(crate) lease: &'a mcp_project::Lease,
}

/// Take the project lock shared with auth setup and app creation and the
/// configuration write lease (for user scope, one lock on the personal state
/// folder), then each destination lock in path order.
pub(super) fn lock<'a>(
    root: &Root,
    paths: impl Iterator<Item = &'a Path>,
    environment: &Environment,
    project_held: bool,
) -> Result<Vec<Box<dyn std::any::Any>>> {
    let busy = |error: anyhow::Error| Error::Busy(format!("{error:#}"));
    let mut held: Vec<Box<dyn std::any::Any>> = Vec::new();
    match root.scope {
        Scope::Project if !project_held => {
            held.push(Box::new(
                mcp_project::lock_entries(&root.path).map_err(busy)?,
            ));
            held.push(Box::new(mcp_project::lease(&root.path).map_err(busy)?));
        }
        Scope::Project => {}
        Scope::User => held.push(Box::new(
            storage::lock(
                &environment.lock_dir,
                &storage::identity(&root.path.join(root.state())),
            )
            .map_err(|error| Error::Busy(error.to_string()))?,
        )),
    }
    let paths: BTreeSet<&Path> = paths.collect();
    for path in paths {
        held.push(Box::new(
            storage::lock(&environment.lock_dir, &storage::identity(path))
                .map_err(|error| Error::Busy(error.to_string()))?,
        ));
    }
    Ok(held)
}

/// Check every effect's entry holds its desired value.
fn verify(root: &Root, operation: &Operation) -> Result<()> {
    if let Some(source) = &operation.source_edit {
        source.verify(root)?;
    }
    for effect in &operation.effects {
        let text = files::read(&root.path.join(&effect.destination), effect.key.is_empty())?;
        let current = observed(
            text.as_deref(),
            effect.format,
            &effect.key,
            &effect.alias,
            effect.list,
            &effect.destination,
        )?;
        if !files::same(
            effect.key.is_empty(),
            effect.desired.as_ref(),
            current.as_ref(),
        ) {
            return Err(Error::Stale(format!(
                "{} in {} does not hold the published value after writing",
                effect.alias, effect.destination
            )));
        }
    }
    Ok(())
}

fn finish(root: &Root, operation: &mut Operation, outcome: Result<()>) -> Result<()> {
    match outcome {
        Ok(()) => {
            state::save_receipts(root, &operation.receipts)?;
            operation.state = OperationState::Complete;
            state::save(root, operation)?;
            state::retire(root)
        }
        Err(error) => {
            operation.state = OperationState::RecoveryRequired;
            operation.failure = Some(error.to_string());
            let _ = state::save(root, operation);
            Err(Error::RecoveryRequired(format!(
                "Publication stopped: {error}. Completed: {}. Pending: {}. Run `{}` to finish or discard it",
                operation
                    .effects
                    .iter()
                    .filter(|e| e.done)
                    .map(|e| e.destination.as_str())
                    .collect::<BTreeSet<_>>()
                    .into_iter()
                    .collect::<Vec<_>>()
                    .join(", "),
                operation
                    .effects
                    .iter()
                    .filter(|e| !e.done)
                    .map(|e| e.destination.as_str())
                    .collect::<BTreeSet<_>>()
                    .into_iter()
                    .collect::<Vec<_>>()
                    .join(", "),
                setup_command(root)
            )))
        }
    }
}

/// Finish an accepted operation: entries already at their desired value are
/// done, entries still at their reviewed value are written, anything else is
/// a conflict that stops finishing. A complete operation reports its outcome.
pub(crate) fn finish_operation(root: &Root, id: &str, environment: &Environment) -> Result<Value> {
    let mut operation = state::load(root, id)?;
    if operation.state.terminal() {
        return Ok(json!({"operation": operation.id, "state": operation.state, "applied": false}));
    }
    let mut paths: Vec<_> = operation
        .destinations()
        .map(|d| root.path.join(d))
        .collect();
    if operation
        .effects
        .iter()
        .any(claude_approvals::adds_approval)
    {
        paths.extend(claude_approvals::read_paths(root, &environment.agent_homes));
    }
    let source = operation
        .source_edit
        .as_ref()
        .map(|edit| edit.path(root))
        .transpose()?;
    let _locks = lock(
        root,
        paths.iter().map(PathBuf::as_path).chain(source.as_deref()),
        environment,
        false,
    )?;
    let mut operation_fresh = state::load(root, id)?;
    if operation_fresh != operation {
        return Err(Error::Stale(
            "The operation changed while waiting for its locks; inspect it again".into(),
        ));
    }
    let outcome = (|| -> Result<()> {
        if let Some(source) = &operation_fresh.source_edit {
            source.apply(root)?;
        }
        replay_effects(root, &mut operation_fresh, environment, None)?;
        files::prune(root, &operation_fresh.effects)?;
        verify(root, &operation_fresh)
    })();
    finish(root, &mut operation_fresh, outcome)?;
    operation = operation_fresh;
    Ok(json!({"operation": operation.id, "state": operation.state, "applied": true}))
}

/// Apply each journaled group after accepting only exact prior or desired
/// values. Approval withdrawals precede native writes, and new approvals
/// follow the verified registration. A file can participate in both phases.
fn replay_effects(
    root: &Root,
    operation: &mut Operation,
    environment: &Environment,
    reviewed: Option<&BTreeMap<String, Document>>,
) -> Result<()> {
    let mut written_documents = BTreeMap::new();
    for ((order, destination), indices) in effect_groups(&operation.effects) {
        let path = root.path.join(&destination);
        let whole = indices
            .iter()
            .any(|&index| operation.effects[index].key.is_empty());
        let owner_only = indices
            .iter()
            .any(|&index| operation.effects[index].owner_only);
        let before = files::read(&path, whole)?;
        if let Some(reviewed) = reviewed
            && written_documents
                .get(&destination)
                .unwrap_or(&reviewed[&destination].before)
                != &before
        {
            return Err(Error::Stale(format!("{destination} changed after review")));
        }
        let approvals = (order == EffectOrder::AddConnectionApproval)
            .then(|| claude_approvals::Inputs::read(root, &environment.agent_homes))
            .transpose()?;
        let mut text = before.clone();
        for &index in &indices {
            let effect = &operation.effects[index];
            let current = observed(
                text.as_deref(),
                effect.format,
                &effect.key,
                &effect.alias,
                effect.list,
                &destination,
            )?;
            let at_desired = files::same(whole, effect.desired.as_ref(), current.as_ref());
            if let Some(approvals) = &approvals {
                let valid = if at_desired {
                    approvals.registration_matches(operation, effect, false)?
                } else {
                    approvals.permits(operation, effect, false)?
                };
                if !valid {
                    return Err(Error::OwnershipConflict(format!(
                        "Claude Code's connection approval for {} no longer matches the reviewed settings or registration; run `{}` to review discarding it",
                        effect.alias,
                        setup_command(root)
                    )));
                }
            }
            let effect = &mut operation.effects[index];
            effect.done = at_desired;
            if at_desired {
                if whole && effect.owner_only && files::needs_owner_only(&path)? {
                    text = effect.desired.as_ref().map(Value::to_string);
                }
                continue;
            }
            if effect.before.as_ref() != current.as_ref() {
                return Err(Error::OwnershipConflict(format!(
                    "{} in {destination} changed outside Hub during publication; run `{}` to review discarding it",
                    effect.alias,
                    setup_command(root)
                )));
            }
            text = if whole {
                effect.desired.as_ref().map(Value::to_string)
            } else {
                Some(written(
                    text.as_deref()
                        .unwrap_or_else(|| empty_document(effect.format)),
                    effect.format,
                    &effect.key,
                    &effect.alias,
                    effect.list,
                    effect.desired.as_ref(),
                    &destination,
                )?)
            };
        }
        if text != before {
            files::write(&path, whole, text.as_deref(), before.as_deref(), owner_only)?;
        }
        if reviewed.is_some() {
            written_documents.insert(destination, text);
        }
        for index in indices {
            operation.effects[index].done = true;
        }
        state::save(root, operation)?;
    }
    Ok(())
}

/// `<surface>:<alias>` for every entry configuration publication owns.
pub(crate) fn owned_entries(root: &Root) -> Result<Vec<String>> {
    let (_, receipts) = state::receipts(root)?;
    Ok(receipts
        .entries
        .values()
        .filter(|receipt| !receipt.key.is_empty())
        .flat_map(|receipt| {
            receipt
                .surfaces
                .iter()
                .map(move |surface| format!("{surface}:{}", receipt.alias))
        })
        .collect())
}

/// Native file texts read once per destination while comparing receipts.
type Texts<'a> = BTreeMap<&'a str, std::result::Result<Option<String>, ()>>;

/// How `receipt`'s native entry compares with what Hub wrote.
fn drift<'a>(root: &Root, receipt: &'a state::Receipt, texts: &mut Texts<'a>) -> &'static str {
    let text = texts
        .entry(receipt.destination.as_str())
        .or_insert_with(|| {
            files::read(
                &root.path.join(&receipt.destination),
                receipt.key.is_empty(),
            )
            .map_err(|_| ())
        });
    match text {
        Err(()) => "unreadable",
        Ok(text) => match observed(
            text.as_deref(),
            receipt.format,
            &receipt.key,
            &receipt.alias,
            receipt.list,
            &receipt.destination,
        ) {
            Ok(Some(value)) if receipt.value == value => "in_sync",
            Ok(Some(_)) => "edited",
            Ok(None) => "missing",
            Err(_) => "unreadable",
        },
    }
}

/// Whether the publication in `root` is unfinished for `surface`: an
/// unresolved operation, or one of its native entries missing or unreadable.
pub(crate) fn incomplete(root: &Root, receipts: &state::Receipts, surface: &str) -> Result<bool> {
    if state::operations(root)?
        .iter()
        .any(|operation| !operation.state.terminal())
    {
        return Ok(true);
    }
    let mut texts = BTreeMap::new();
    Ok(receipts
        .entries
        .values()
        .filter(|receipt| receipt.surfaces.iter().any(|s| s == surface))
        .any(|receipt| matches!(drift(root, receipt, &mut texts), "missing" | "unreadable")))
}

/// Receipts, their drift from native files, and unfinished operations.
pub(crate) fn status(root: &Root) -> Result<Value> {
    let (_, receipts) = state::receipts(root)?;
    let mut entries = Vec::new();
    let mut texts = BTreeMap::new();
    for receipt in receipts.entries.values() {
        let drift = drift(root, receipt, &mut texts);
        entries.push(json!({
            "server": receipt.server,
            "destination": receipt.destination,
            "alias": receipt.alias,
            "surfaces": receipt.surfaces,
            "drift": drift,
        }));
    }
    let pending: Vec<Value> = state::operations(root)?
        .into_iter()
        .filter(|operation| !operation.state.terminal())
        .map(|operation| {
            json!({
                "operation": operation.id,
                "state": operation.state,
                "pending": operation.effects.iter().filter(|e| !e.done).map(|e| format!("{} in {}", e.alias, e.destination)).collect::<Vec<_>>(),
                "failure": operation.failure,
                "next": setup_command(root),
            })
        })
        .collect();
    Ok(json!({"owned_entries": entries, "unresolved_operations": pending}))
}

#[cfg(test)]
mod tests;
