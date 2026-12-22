//! `hub mcp auth setup`: routes agents' remote OAuth servers through Hub's
//! loopback passthrough after a review, and restores their direct URLs with
//! `--remove`. Setup edits only the selected entries, contacts no server and
//! starts no login: a native agent establishes the shared login afterwards. Servers
//! that send a static API key or token stay as the agent configures them.

use super::{
    entry::{self, Location, Remote},
    home::{Home, Overrides},
    key::{self, Target},
    settings::{DEFAULT_PORT, Settings},
};
use crate::integrations::mcp_config::bridge;
use crate::integrations::mcp_options::{AuthSetup, Cancelled, Scope};
use crate::integrations::mcp_project;
use crate::integrations::native_client::Client;
use crate::interface::console::Console;
use anyhow::{Context, Result, bail, ensure};
use canonic_tui_kit::picker::Choice;
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    fmt::Write as _,
    fs,
    io::{IsTerminal, Write},
    path::{Path, PathBuf},
};

mod managed;

const CLIENTS: [Client; 2] = [Client::Claude, Client::Codex];

#[derive(Clone, Copy)]
enum Switch {
    ToHub,
    ToNative,
}

impl Switch {
    fn owner(self) -> &'static str {
        match self {
            Self::ToHub => "hub",
            Self::ToNative => "native",
        }
    }

    fn summary(self) -> &'static str {
        match self {
            Self::ToHub => "Share one Hub-held login",
            Self::ToNative => "Use each agent's own login",
        }
    }
}

/// The first lines of a login-owner review: the server, scope, folder and switch.
fn review_header(key: &str, user: bool, dir: &Path, switch: Switch, agents: &str) -> String {
    format!(
        "MCP login for {key} ({}) in {}\n  {} for {agents}\n",
        if user { "user" } else { "project" },
        crate::escape_controls(&dir.to_string_lossy()),
        switch.summary()
    )
}

fn sign_in<'a>(switch: Switch, entries: impl Iterator<Item = (Client, &'a str)>) -> Value {
    let steps = entries.map(|(agent, alias)| json!({"agent":agent.name(),"server":alias,"instruction":login(agent, alias)})).collect::<Vec<_>>();
    if steps.is_empty() {
        return Value::Null;
    }
    json!({"mode":match switch { Switch::ToHub => "one", Switch::ToNative => "each" }, "steps":steps})
}

fn login(agent: Client, key: &str) -> String {
    let key = crate::interface::output::shell_quote(key);
    match agent {
        Client::Codex => format!("codex mcp login {key}"),
        Client::Claude => format!("/mcp in Claude Code, then authenticate {key}"),
    }
}

fn print_sign_in(plan: &Value) {
    let Some(steps) = plan["steps"].as_array() else {
        return;
    };
    if plan["mode"] == "one" {
        if let Some(step) = steps
            .iter()
            .find(|step| step["agent"] == "codex")
            .or_else(|| steps.first())
        {
            println!(
                "If prompted, sign in once: {}",
                step["instruction"].as_str().unwrap_or_default()
            );
        }
    } else {
        println!("If prompted, sign in separately in each affected agent:");
        for step in steps {
            println!("  {}", step["instruction"].as_str().unwrap_or_default());
        }
    }
}

/// One file's server entries by key.
type Entries = Vec<(String, Value)>;

/// What setup does to the selected servers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Mode {
    /// Move existing remote OAuth entries with these keys to the passthrough.
    Move(Vec<String>),
    /// Add a new server under `key` as a passthrough entry.
    Add { key: String, target: Target },
    /// Restore the direct URLs of these passthrough or earlier bridge entries.
    Remove(Vec<String>),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Action {
    Move,
    Add,
    Remove,
}

/// One entry setup changes.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Change {
    pub(crate) agent: Client,
    pub(crate) key: String,
    pub(crate) action: Action,
    pub(crate) path: PathBuf,
    pub(crate) before: Option<Value>,
    pub(crate) after: Value,
}

impl Change {
    /// How a person logs this agent in after the change: the agent's own
    /// login, as for any HTTP server. `None` when the change restores a
    /// direct URL.
    pub(crate) fn login(&self) -> Option<String> {
        (self.action != Action::Remove).then(|| login(self.agent, &self.key))
    }

    /// The entry this change replaces held a static API key.
    fn had_static_secret(&self) -> bool {
        self.before
            .as_ref()
            .and_then(entry::legacy_target)
            .is_some_and(|(_, secret)| secret)
    }
}

/// What one entry's change does, before it is placed in a file.
struct Step {
    action: Action,
    after: Value,
}

impl Step {
    fn new(action: Action, after: Value) -> Self {
        Self { action, after }
    }
}

struct FileEdit {
    agent: Client,
    before: Option<Vec<u8>>,
    after: Vec<u8>,
}

/// A reviewed set of changes and the file contents they produce.
pub(crate) struct Plan {
    location: Location,
    pub(crate) changes: Vec<Change>,
    files: Vec<FileEdit>,
    /// Whether `hub` was found on `PATH`.
    on_path: bool,
    /// The user's passthrough port, when it is not the one entries name.
    moved_port: Option<u16>,
    project_ids: Option<Vec<String>>,
}

/// Where `hub` is on the search path `path`, as listed there: a symlink is
/// kept, so an upgrade that replaces its target keeps working. Relative
/// entries are skipped.
fn hub_on_path(path: Option<&std::ffi::OsStr>) -> Option<PathBuf> {
    let name = if cfg!(windows) { "hub.exe" } else { "hub" };
    std::env::split_paths(path?)
        .filter(|dir| dir.is_absolute())
        .map(|dir| dir.join(name))
        .find(|candidate| executable(candidate))
}

fn executable(path: &Path) -> bool {
    let Ok(metadata) = fs::metadata(path) else {
        return false;
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        metadata.is_file() && metadata.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        metadata.is_file()
    }
}

/// The installed `hub`: the one on `PATH`, else the one this process came from,
/// so setup run by a desktop agent without the shell's `PATH` still finds it.
pub(crate) fn installed_hub() -> Option<PathBuf> {
    hub_on_path(std::env::var_os("PATH").as_deref())
        .or_else(|| installation(&std::env::current_exe().ok()?))
}

/// The installed `hub` that `running` belongs to. The MCP server runs from an
/// image at `<bin>/.hub-mcp/<digest>/hub`, which a later install removes.
fn installation(running: &Path) -> Option<PathBuf> {
    let name = running
        .file_name()
        .filter(|_| running.file_stem().is_some_and(|stem| stem == "hub"))?;
    let store = running.ancestors().nth(2)?;
    let installed = if store.ends_with(".hub-mcp") {
        store.with_file_name(name)
    } else {
        running.to_owned()
    };
    executable(&installed).then_some(installed)
}

/// The command a login entry runs. Project files are shared, so they run `hub`
/// from `PATH`. A user's own files name the installed executable, because
/// agents started from the desktop often lack the shell's `PATH`.
pub(crate) fn helper_command(scope: Scope, found: Option<&Path>) -> String {
    match (scope, found.and_then(Path::to_str)) {
        (Scope::User, Some(path)) => path.to_owned(),
        _ => "hub".to_owned(),
    }
}

/// The user's `mcp_auth.port` when it differs from the port entries name.
fn moved_port() -> Option<u16> {
    let overrides = Overrides::from_environment();
    let home = Home::locate(&overrides).ok()?;
    let port = Settings::load(&home.settings()).ok()?.port();
    (port != DEFAULT_PORT).then_some(port)
}

/// Compute every change for `agents` without writing. `strict` refuses an
/// agent that lacks a named entry instead of skipping it.
pub(crate) fn plan(
    location: &Location,
    mode: &Mode,
    agents: &[Client],
    strict: bool,
) -> Result<Plan> {
    let found = hub_on_path(std::env::var_os("PATH").as_deref());
    plan_with(location, mode, agents, strict, found.as_deref())
}

/// [`plan`] with `hub` at `found` on `PATH`, or not on it.
fn plan_with(
    location: &Location,
    mode: &Mode,
    agents: &[Client],
    strict: bool,
    found: Option<&Path>,
) -> Result<Plan> {
    ensure!(!agents.is_empty(), "Select at least one agent with --agent");
    let command = helper_command(location.scope, found);
    let managed = managed(location)?;
    let mut files: BTreeMap<Client, (Option<Vec<u8>>, Entries)> = BTreeMap::new();
    for &agent in agents {
        let bytes = location.read(agent)?;
        let entries = entry::entries(agent, bytes.as_deref())
            .with_context(|| format!("Read {}", location.path(agent).display()))?;
        files.insert(agent, (bytes, entries));
    }
    let project_ids = (location.scope == Scope::Project && !matches!(mode, Mode::Remove(_)))
        .then(|| bridge::project_ids(&location.dir))
        .transpose()?;
    let project_id = match &project_ids {
        Some(ids) => {
            ensure!(
                ids.len() <= 1,
                "The project's passthrough entries carry different project IDs ({}); make them match before adding another",
                ids.join(", ")
            );
            Some(match ids.iter().next() {
                Some(id) => id.clone(),
                None => key::new_project_id()?,
            })
        }
        _ => None,
    };
    let mut changes = Vec::new();
    for (&agent, (_, entries)) in &files {
        let find = |key: &str| entries.iter().find(|(name, _)| name == key).map(|(_, v)| v);
        let keys: Vec<&String> = match mode {
            Mode::Move(keys) | Mode::Remove(keys) => keys.iter().collect(),
            Mode::Add { key, .. } => vec![key],
        };
        for key in keys {
            ensure!(
                !managed.contains(&format!("{}:{key}", agent.name())),
                "Hub owns the {} entry {key}, but its definition was not found; select the project and definition ID or use --agent-config for its source marker",
                agent.name()
            );
            let existing = find(key);
            let step = match mode {
                Mode::Move(_) => move_entry(agent, key, existing, project_id.clone(), &command)?,
                Mode::Add { target, .. } => {
                    let target = Target {
                        project_id: project_id.clone(),
                        ..target.clone()
                    };
                    add_entry(agent, key, existing, &target, &command)?
                }
                Mode::Remove(_) => remove_entry(agent, existing),
            };
            match step {
                Some(step) => changes.push(Change {
                    agent,
                    key: key.clone(),
                    action: step.action,
                    path: location.path(agent),
                    // Shown in reviews, JSON and debug output: never with a secret.
                    before: existing.map(redacted),
                    after: step.after,
                }),
                None if strict && !already_configured(mode, agent, key, existing) => bail!(
                    "{} has no entry {key} that setup can change in {}",
                    agent.name(),
                    location.path(agent).display()
                ),
                None => {}
            }
        }
    }
    let mut edits = Vec::new();
    for (agent, (before, _)) in files {
        let mine: Vec<&Change> = changes.iter().filter(|c| c.agent == agent).collect();
        if mine.is_empty() {
            continue;
        }
        if location.scope == Scope::User {
            refuse_link(&location.path(agent))?;
        }
        let after = match agent {
            Client::Claude => edit_claude(before.as_deref(), &mine)?,
            Client::Codex => edit_codex(before.as_deref(), &mine)?,
        };
        edits.push(FileEdit {
            agent,
            before,
            after,
        });
    }
    Ok(Plan {
        location: location.clone(),
        changes,
        files: edits,
        on_path: found.is_some(),
        moved_port: None,
        project_ids,
    })
}

fn already_configured(mode: &Mode, agent: Client, key: &str, existing: Option<&Value>) -> bool {
    let Some(existing) = existing else {
        return false;
    };
    match mode {
        Mode::Move(_) => entry::passthrough_target(existing).is_some(),
        Mode::Remove(_) => entry::remote(agent, key, existing).is_ok_and(|remote| remote.is_some()),
        Mode::Add { .. } => true,
    }
}

fn move_entry(
    agent: Client,
    key: &str,
    existing: Option<&Value>,
    project_id: Option<String>,
    command: &str,
) -> Result<Option<Step>> {
    let Some(existing) = existing else {
        return Ok(None);
    };
    if entry::passthrough_target(existing).is_some() {
        return Ok(None);
    }
    let Some(remote) = entry::remote(agent, key, existing)? else {
        bail!(
            "{key} in {}'s configuration is not a remote server that logs in with OAuth; servers that send an API key or token stay as they are",
            agent.name()
        );
    };
    let target = remote.target(project_id);
    target.validate()?;
    Ok(Some(Step::new(
        Action::Move,
        entry::to_passthrough_entry(agent, Some(existing), &target, command),
    )))
}

fn add_entry(
    agent: Client,
    key: &str,
    existing: Option<&Value>,
    target: &Target,
    command: &str,
) -> Result<Option<Step>> {
    target.validate()?;
    let desired = entry::to_passthrough_entry(agent, None, target, command);
    match existing {
        None => Ok(Some(Step::new(Action::Add, desired))),
        Some(existing) if entry::passthrough_target(existing).as_ref() == Some(target) => Ok(None),
        Some(_) => bail!(
            "{} already has a server named {key}; choose another --name or move it with hub mcp auth setup {key}",
            agent.name()
        ),
    }
}

fn remove_entry(agent: Client, existing: Option<&Value>) -> Option<Step> {
    let existing = existing?;
    let target = entry::passthrough_target(existing)
        .or_else(|| entry::legacy_target(existing).map(|(target, _)| target))?;
    Some(Step::new(
        Action::Remove,
        entry::to_native_entry(agent, Some(existing), &target),
    ))
}

/// An entry with its header values hidden, for review and JSON output.
fn redacted(entry: &Value) -> Value {
    let mut entry = entry.clone();
    for field in ["headers", "http_headers"] {
        if let Some(headers) = entry.get_mut(field).and_then(Value::as_object_mut) {
            for value in headers.values_mut() {
                *value = json!("<secret>");
            }
        }
    }
    entry
}

/// Entries Hub's configuration management records as its own.
fn managed(location: &Location) -> Result<Vec<String>> {
    use crate::integrations::agent_config::{layout, publication};
    let scope = layout::Scope::from(location.scope);
    Ok(publication::owned_entries(&layout::Root::new(
        location.dir.clone(),
        scope,
    ))?)
}

fn edit_claude(bytes: Option<&[u8]>, changes: &[&Change]) -> Result<Vec<u8>> {
    let mut config: Value = bytes
        .map_or_else(|| Ok(json!({})), serde_json::from_slice)
        .context("Invalid Claude Code configuration")?;
    ensure!(config.is_object(), "Invalid Claude Code configuration");
    if config.get("mcpServers").is_none() {
        config["mcpServers"] = json!({});
    }
    let servers = config["mcpServers"]
        .as_object_mut()
        .context("Invalid mcpServers map")?;
    for change in changes {
        servers.insert(change.key.clone(), change.after.clone());
    }
    let mut bytes = serde_json::to_vec_pretty(&config)?;
    bytes.push(b'\n');
    Ok(bytes)
}

fn edit_codex(bytes: Option<&[u8]>, changes: &[&Change]) -> Result<Vec<u8>> {
    let text = std::str::from_utf8(bytes.unwrap_or_default())
        .context("Invalid Codex configuration encoding")?;
    let mut doc: toml_edit::DocumentMut = text
        .parse()
        .map_err(|_| anyhow::anyhow!("Invalid Codex configuration"))?;
    if doc.get("mcp_servers").is_none() {
        let mut servers = toml_edit::Table::new();
        servers.set_implicit(true);
        doc["mcp_servers"] = toml_edit::Item::Table(servers);
    }
    let servers = doc["mcp_servers"]
        .as_table_mut()
        .context("Expected a Codex mcp_servers table")?;
    for change in changes {
        let desired = change.after.as_object().context("Invalid entry")?;
        if servers.get(&change.key).is_none_or(|item| !item.is_table()) {
            servers.insert(&change.key, toml_edit::Item::Table(toml_edit::Table::new()));
        }
        let table = servers[change.key.as_str()]
            .as_table_mut()
            .context("Expected a Codex server table")?;
        // Touch only keys whose value changes, so comments on the rest survive.
        let stale: Vec<String> = table
            .iter()
            .map(|(name, _)| name.to_owned())
            .filter(|name| !desired.contains_key(name))
            .collect();
        for name in stale {
            table.remove(&name);
        }
        for (name, value) in desired {
            if table.get(name).map(bridge::toml_value).as_ref() != Some(value) {
                table.insert(name, toml_item(value)?);
            }
        }
    }
    Ok(doc.to_string().into_bytes())
}

fn toml_item(value: &Value) -> Result<toml_edit::Item> {
    Ok(match value {
        Value::Object(object) => {
            let mut table = toml_edit::Table::new();
            for (name, value) in object {
                table.insert(name, toml_item(value)?);
            }
            toml_edit::Item::Table(table)
        }
        other => toml_edit::Item::Value(toml_scalar(other)?),
    })
}

fn toml_scalar(value: &Value) -> Result<toml_edit::Value> {
    Ok(match value {
        Value::String(text) => text.as_str().into(),
        Value::Bool(flag) => (*flag).into(),
        Value::Number(number) => match number.as_i64() {
            Some(integer) => integer.into(),
            None => number.as_f64().context("Invalid number")?.into(),
        },
        Value::Array(items) => {
            let mut array = toml_edit::Array::new();
            for item in items {
                array.push(toml_scalar(item)?);
            }
            array.into()
        }
        Value::Object(object) => {
            let mut table = toml_edit::InlineTable::new();
            for (name, value) in object {
                table.insert(name, toml_scalar(value)?);
            }
            table.into()
        }
        Value::Null => bail!("Codex configuration cannot hold null"),
    })
}

impl Plan {
    /// Write every planned file, refusing any file that changed since review.
    /// When one cannot be written, the files already written are restored to
    /// their reviewed contents, newest first.
    pub(crate) fn apply(&self) -> Result<()> {
        let _entries = self
            .location
            .project()
            .map(mcp_project::lock_entries)
            .transpose()?;
        if let Some(before) = &self.project_ids {
            ensure!(
                &bridge::project_ids(&self.location.dir)? == before,
                "Project login identity changed after review; rerun setup"
            );
        }
        let owned = managed(&self.location)?;
        ensure!(
            self.changes.iter().all(|change| !owned.contains(&format!(
                "{}:{}",
                change.agent.name(),
                change.key
            ))),
            "Hub publication took ownership of a selected entry after review; rerun setup"
        );
        for file in &self.files {
            ensure!(
                self.location.read(file.agent)? == file.before,
                "{} changed since review; rerun setup",
                self.location.path(file.agent).display()
            );
        }
        for (index, file) in self.files.iter().enumerate() {
            if let Err(error) = self.put(file.agent, file.before.as_deref(), Some(&file.after)) {
                let mut restored = true;
                for written in self.files[..index].iter().rev() {
                    restored &= self
                        .put(
                            written.agent,
                            Some(&written.after),
                            written.before.as_deref(),
                        )
                        .is_ok();
                }
                return Err(if restored {
                    error
                } else {
                    error.context("An earlier configuration file could not be restored; check it before rerunning setup")
                });
            }
        }
        Ok(())
    }

    /// Replace one agent's file, which must still hold `expected`, with
    /// `content`; without `content`, delete a file setup created.
    fn put(&self, agent: Client, expected: Option<&[u8]>, content: Option<&[u8]>) -> Result<()> {
        let path = self.location.path(agent);
        if self.location.scope == Scope::User
            && let Some(content) = content
        {
            return write_user(&path, expected, content);
        }
        ensure!(
            self.location.read(agent)?.as_deref() == expected,
            "{} changed during setup; rerun setup",
            path.display()
        );
        match content {
            Some(content) => mcp_project::publish(
                &self.location.dir,
                self.location.relative(agent),
                content,
                true,
            ),
            None => fs::remove_file(&path).with_context(|| format!("Remove {}", path.display())),
        }
    }

    pub(crate) fn json(&self, applied: bool) -> Value {
        json!({
            "scope": match self.location.scope { Scope::Project => "project", Scope::User => "user" },
            "changes": self.changes.iter().map(|change| json!({
                "agent": change.agent.name(),
                "server": change.key,
                "action": change.action,
                "file": change.path,
                "before": change.before,
                "after": change.after,
                "login": change.login(),
            })).collect::<Vec<_>>(),
            "hub_on_path": self.on_path,
            "applied": applied,
        })
    }

    fn sign_in(&self, switch: Switch) -> Value {
        sign_in(
            switch,
            self.changes
                .iter()
                .filter(|change| !change.had_static_secret())
                .map(|change| (change.agent, change.key.as_str())),
        )
    }

    fn short_review(&self, switch: Switch) -> String {
        let Some(first) = self.changes.first() else {
            return "Already configured.\n".into();
        };
        let agents = self
            .changes
            .iter()
            .map(|change| change.agent.name())
            .collect::<Vec<_>>()
            .join(", ");
        let mut text = review_header(
            &first.key,
            self.location.scope == Scope::User,
            &self.location.dir,
            switch,
            &agents,
        );
        self.warnings(&mut text);
        text
    }

    pub(crate) fn review(&self) -> String {
        if self.changes.is_empty() {
            return "Nothing to change: the selected entries already match.\n".to_owned();
        }
        let mut text = String::new();
        for change in &self.changes {
            let verb = match change.action {
                Action::Move => "route through Hub's passthrough",
                Action::Add => "add through Hub's passthrough",
                Action::Remove => "restore the direct URL",
            };
            let _ = writeln!(
                text,
                "{} · {} · {}: {verb}",
                change.agent.name(),
                change.path.display(),
                change.key
            );
            if let Some(before) = &change.before {
                let _ = writeln!(text, "  before: {}", summary(before));
            }
            let _ = writeln!(text, "  after:  {}", summary(&change.after));
            if let Some(login) = change.login() {
                let _ = writeln!(text, "  login:  {login}");
            }
        }
        text.push_str("Other servers and settings stay as they are. Setup does not log in: log in through one agent, and other agents under your OS account reuse the login by default. Native mode requires a local login in each agent.\n");
        self.warnings(&mut text);
        text
    }

    fn warnings(&self, text: &mut String) {
        if self.changes.iter().any(Change::had_static_secret) {
            text.push_str("Restore the API key in the affected agent's own configuration.\n");
        }
        let clients: std::collections::BTreeSet<(&str, String)> = self
            .changes
            .iter()
            .filter(|change| change.action != Action::Remove)
            .filter_map(|change| {
                entry::passthrough_target(&change.after)
                    .and_then(|target| target.client_id)
                    .map(|client| (change.key.as_str(), client))
            })
            .collect();
        for (key, client) in clients {
            let _ = writeln!(
                text,
                "{key} logs in with the app's OAuth client {client}: the app must list Hub's callback, http://127.0.0.1:{DEFAULT_PORT}/callback, or the provider refuses the login. Apps from `hub mcp app create` list it."
            );
        }
        let routed = self
            .changes
            .iter()
            .any(|change| change.action != Action::Remove);
        if routed && !self.on_path {
            text.push_str(
                "hub is not on PATH, so agents cannot run the headers helper that starts Hub's passthrough; install it in a directory on PATH, then rerun setup.\n",
            );
        }
        if routed && let Some(port) = self.moved_port {
            let _ = writeln!(
                text,
                "Your settings move Hub's passthrough to port {port}, but entries name port {DEFAULT_PORT} so they work for everyone; give your agents local entries with port {port}."
            );
        }
        if self.location.scope == Scope::User
            && self
                .changes
                .iter()
                .any(|change| change.agent == Client::Claude)
        {
            // Claude Code keeps its own state in this file and saves it while
            // it runs, which can write back the old entry.
            text.push_str(
                "Claude Code saves ~/.claude.json while it runs and may write the old entry back; quit it before applying, then check the entry.\n",
            );
        }
    }
}

fn summary(entry: &Value) -> String {
    if entry::passthrough_target(entry).is_some() {
        let url = entry.get("url").and_then(Value::as_str).unwrap_or("?");
        return format!("{url} through Hub (headers helper: hub mcp auth headers)");
    }
    if let Some((target, static_secret)) = entry::legacy_target(entry) {
        let key = if static_secret {
            " with a Hub-held API key; give the agent its key again"
        } else {
            ""
        };
        return format!("earlier Hub bridge to {}{key}", target.url);
    }
    let url = entry.get("url").and_then(Value::as_str).unwrap_or("?");
    let client = entry
        .get("oauth")
        .and_then(|oauth| oauth.get("clientId").or_else(|| oauth.get("client_id")))
        .and_then(Value::as_str)
        .map_or_else(String::new, |id| format!(" (OAuth client {id})"));
    let headers: Vec<&str> = ["headers", "http_headers", "env_http_headers"]
        .iter()
        .filter_map(|field| entry.get(*field).and_then(Value::as_object))
        .flat_map(|headers| headers.keys().map(String::as_str))
        .chain(entry.get("bearer_token_env_var").map(|_| "Authorization"))
        .collect();
    let secret = if headers.is_empty() {
        String::new()
    } else {
        format!(" (static {} header)", headers.join(", "))
    };
    format!("remote {url}{client}{secret}")
}

/// Refuse a user configuration file that is a symbolic link, as dotfile
/// managers make them: replacing it would turn the link into a plain file and
/// leave its source unchanged. A linked directory above it is fine, since the
/// file is replaced inside it.
fn refuse_link(path: &Path) -> Result<()> {
    let linked = path
        .symlink_metadata()
        .is_ok_and(|meta| meta.file_type().is_symlink());
    ensure!(
        !linked,
        "{} is a symbolic link, which setup would replace with a plain file; apply the entries --dry-run --json shows to the file it points to, or replace the link with a copy and rerun setup",
        path.display()
    );
    Ok(())
}

/// Atomically replace a user configuration file, keeping its permissions.
fn write_user(path: &Path, expected: Option<&[u8]>, content: &[u8]) -> Result<()> {
    refuse_link(path)?;
    let parent = path.parent().context("Configuration file has no parent")?;
    fs::create_dir_all(parent)?;
    let permissions = fs::metadata(path).ok().map(|meta| meta.permissions());
    let temporary = path.with_extension(format!("hub-{}.tmp", std::process::id()));
    let result = (|| -> Result<()> {
        let mut options = fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut out = options.open(&temporary)?;
        out.write_all(content)?;
        if let Some(permissions) = &permissions {
            fs::set_permissions(&temporary, permissions.clone())?;
        }
        mcp_project::sync(&out)?;
        let current = fs::read(path).ok();
        ensure!(
            current.as_deref() == expected,
            "{} changed during setup; rerun setup",
            path.display()
        );
        fs::rename(&temporary, path)?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    result.with_context(|| format!("Write {}", path.display()))
}

fn interactive() -> bool {
    std::io::stdin().is_terminal() && std::io::stdout().is_terminal()
}

const CANCELLED: Cancelled = Cancelled("Cancelled; no configuration changed");

pub(crate) fn run(args: &AuthSetup, marker: Option<&Path>) -> Result<()> {
    let location = Location::resolve(&args.selection)?;
    let terminal = interactive() && !args.selection.json;
    let switch = if args.remove {
        Switch::ToNative
    } else {
        Switch::ToHub
    };
    let effective = if args
        .server
        .as_ref()
        .is_some_and(|server| server.contains("://"))
    {
        None
    } else {
        managed::load(&location, marker)?
    };
    let mode = mode(args, &location, terminal, effective.as_ref(), switch)?;
    if let (Some(effective), Mode::Move(keys) | Mode::Remove(keys)) = (&effective, &mode)
        && let [key] = keys.as_slice()
        && let Some(server) = managed::server(effective, key)?
    {
        return managed::Plan::prepare(effective, server, args, switch)?.run(args, terminal);
    }
    let json = args.selection.json;
    let (agents, strict) = agents(args, &location, &mode)?;
    let mut plan = plan(&location, &mode, &agents, strict)?;
    plan.moved_port = moved_port();
    if args.dry_run || plan.changes.is_empty() {
        output(&plan, json, false, switch);
        return Ok(());
    }
    confirm(args, terminal, &plan.short_review(switch))?;
    plan.apply()?;
    if json {
        output(&plan, true, true, switch);
        return Ok(());
    }
    println!(
        "Updated {} entr{}. Agents pick up the change when they next load their MCP servers.",
        plan.changes.len(),
        if plan.changes.len() == 1 { "y" } else { "ies" }
    );
    print_sign_in(&plan.sign_in(switch));
    Ok(())
}

fn confirm(args: &AuthSetup, terminal: bool, review: &str) -> Result<()> {
    ensure!(
        args.yes || terminal,
        "Setup changes agent configuration only after confirmation; inspect with --dry-run, then run in a terminal or use --yes with command authorization"
    );
    if !args.selection.json {
        print!("{review}");
    }
    if !args.yes && !Console::confirm("Apply these changes?")? {
        bail!(CANCELLED);
    }
    Ok(())
}

fn output(plan: &Plan, json: bool, applied: bool, switch: Switch) {
    if json {
        let mut report = plan.json(applied);
        report["owner"] = json!(switch.owner());
        report["changed"] = json!(!plan.changes.is_empty());
        report["sign_in"] = plan.sign_in(switch);
        println!("{}", crate::integrations::mcp_options::json_result(report));
    } else {
        print!("{}", plan.review());
    }
}

fn mode(
    args: &AuthSetup,
    location: &Location,
    terminal: bool,
    effective: Option<&crate::integrations::agent_config::resolve::Effective>,
    switch: Switch,
) -> Result<Mode> {
    if let Some(server) = &args.server {
        if server.contains("://") {
            ensure!(!args.remove, "--remove takes a server key, not a URL");
            let key = args
                .name
                .clone()
                .context("A new server needs --name for its server key")?;
            ensure!(valid_key(&key), "Invalid server key: {key}");
            return Ok(Mode::Add {
                key,
                target: Target {
                    url: server.clone(),
                    client_id: None,
                    callback_url: None,
                    callback_port: None,
                    project_id: None,
                },
            });
        }
        ensure!(
            args.name.is_none(),
            "--name applies only to a new server given by URL"
        );
        return Ok(if args.remove {
            Mode::Remove(vec![server.clone()])
        } else {
            Mode::Move(vec![server.clone()])
        });
    }
    ensure!(
        terminal,
        "Name a server key or URL; choosing from a list needs an interactive terminal"
    );
    let agents = if args.agent.is_empty() {
        CLIENTS.to_vec()
    } else {
        args.agent.clone()
    };
    let mut candidates: BTreeMap<_, _> = candidates(location, &agents, args.remove)?
        .into_iter()
        .collect();
    if let Some(effective) = effective {
        for server in managed::candidates(effective, switch) {
            candidates.insert(
                server.id.clone(),
                format!("Hub definition · {}", server.agents.effective.join(", ")),
            );
        }
    }
    ensure!(
        !candidates.is_empty(),
        "{} in {}",
        if args.remove {
            "No Hub passthrough entries"
        } else {
            "No remote servers that log in with OAuth"
        },
        agents
            .iter()
            .map(|agent| location.path(*agent).display().to_string())
            .collect::<Vec<_>>()
            .join(" or ")
    );
    let choices = candidates
        .iter()
        .map(|(key, detail)| {
            let mut choice = Choice::new(key.clone(), key.clone());
            choice.detail.clone_from(detail);
            choice
        })
        .collect();
    let title = if args.remove {
        "Restore the direct URLs of"
    } else {
        "Route through Hub's passthrough"
    };
    let key = canonic_tui_kit::runtime::prompts::choose_choices(title, "", choices, None)?
        .ok_or(CANCELLED)?;
    let keys = vec![key];
    Ok(if args.remove {
        Mode::Remove(keys)
    } else {
        Mode::Move(keys)
    })
}

/// Server keys setup can change in `agents`, with which agents and where.
fn candidates(
    location: &Location,
    agents: &[Client],
    remove: bool,
) -> Result<Vec<(String, String)>> {
    let mut found: BTreeMap<String, (Vec<&str>, String)> = BTreeMap::new();
    for &agent in agents {
        let bytes = location.read(agent)?;
        for (key, value) in entry::entries(agent, bytes.as_deref())? {
            let url = if remove {
                entry::passthrough_target(&value)
                    .or_else(|| entry::legacy_target(&value).map(|(target, _)| target))
                    .map(|target| target.url)
            } else {
                entry::remote(agent, &key, &value)
                    .ok()
                    .flatten()
                    .map(|remote: Remote| remote.url)
            };
            if let Some(url) = url {
                let slot = found.entry(key).or_insert_with(|| (Vec::new(), url));
                slot.0.push(agent.name());
            }
        }
    }
    Ok(found
        .into_iter()
        .map(|(key, (agents, url))| (key, format!("{url} · {}", agents.join(", "))))
        .collect())
}

fn agents(args: &AuthSetup, location: &Location, mode: &Mode) -> Result<(Vec<Client>, bool)> {
    if !args.agent.is_empty() {
        let mut agents = args.agent.clone();
        agents.sort();
        agents.dedup();
        return Ok((agents, true));
    }
    let present = |agent: Client| -> Result<bool> {
        let keys: Vec<&String> = match mode {
            Mode::Move(keys) | Mode::Remove(keys) => keys.iter().collect(),
            Mode::Add { .. } => return Ok(on_path(agent.name())),
        };
        let bytes = location.read(agent)?;
        let entries = entry::entries(agent, bytes.as_deref())?;
        Ok(entries.iter().any(|(key, _)| keys.contains(&key)))
    };
    let agents: Vec<Client> = CLIENTS
        .into_iter()
        .filter_map(|agent| present(agent).map(|yes| yes.then_some(agent)).transpose())
        .collect::<Result<_>>()?;
    ensure!(
        !agents.is_empty(),
        "No matching agent configuration; use --agent to select an agent"
    );
    Ok((agents, false))
}

fn on_path(name: &str) -> bool {
    std::env::var_os("PATH")
        .is_some_and(|path| std::env::split_paths(&path).any(|dir| executable(&dir.join(name))))
}

fn valid_key(key: &str) -> bool {
    !key.is_empty()
        && key.len() <= 64
        && key
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"-_".contains(&c))
}

#[cfg(test)]
mod tests;
