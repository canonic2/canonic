//! Native agent protocol adapters and their shared lifecycle contracts.
use crate::enforcement::protocol::NativeApproval;
use serde_json::Value;
use std::path::Path;

mod antigravity;
mod claude_code;
pub(crate) use claude_code::permissions as claude_permissions;
mod codex;
pub(crate) use codex::permissions as codex_permissions;
mod copilot;
pub(crate) mod detection;
mod feedback;
mod gemini;
mod hook;
pub(crate) mod hub_tool_decisions;
pub(crate) mod hub_workspace;
mod json_mcp;
mod mcp_scopes;
pub(crate) mod opencode;
pub(crate) use mcp_scopes::{
    OUTSIDE_PROJECT as MCP_OUTSIDE_PROJECT, Observation as McpObservation,
};
pub(crate) mod review;
pub(crate) mod setup;
mod working_files;
#[cfg(test)]
pub(crate) use hook::finalize_native;
pub(crate) use hook::run;
#[cfg(test)]
pub(crate) use hook::translate_event;
pub(crate) use working_files::temporary_candidates;

pub(crate) static ADAPTERS: &[&dyn AgentAdapter] = &[
    &claude_code::ClaudeCode,
    &codex::Codex,
    &gemini::Gemini,
    &antigravity::Antigravity,
    &copilot::Copilot,
    &opencode::OpenCode,
];

pub(crate) fn find(name: &str) -> Option<&'static dyn AgentAdapter> {
    ADAPTERS.iter().copied().find(|a| a.spec().id == name)
}

/// Resolve historical Shield agent IDs to their canonical ID.
pub(crate) fn canonical_id(name: &str) -> &str {
    match name {
        "copilot" => "copilot-cli",
        other => other,
    }
}

/// A valid vendor tool either maps to an operation or needs no operation check.
pub(crate) enum ToolMapping {
    Operation(Value),
    Unmapped,
}

impl ToolMapping {
    fn into_operation(self) -> Option<Value> {
        match self {
            Self::Operation(value) => Some(value),
            Self::Unmapped => None,
        }
    }
}

pub(crate) fn names() -> clap::builder::PossibleValuesParser {
    clap::builder::PossibleValuesParser::new(ADAPTERS.iter().map(|a| a.spec().id))
}

/// Accepted `--agent` values for `__internal native-hook`, including legacy
/// `copilot` callbacks installed before the ID aligned to `copilot-cli`.
pub(crate) fn native_hook_names() -> clap::builder::PossibleValuesParser {
    clap::builder::PossibleValuesParser::new(
        ADAPTERS
            .iter()
            .map(|a| clap::builder::PossibleValue::new(a.spec().id))
            .chain(std::iter::once(
                clap::builder::PossibleValue::new("copilot").hide(true),
            )),
    )
}

pub(crate) fn label(name: &str) -> &str {
    let canonical = canonical_id(name);
    find(canonical)
        .map(|a| a.spec().label)
        .or_else(|| canonic_agent_kit::surface(canonical).map(|s| s.name))
        .unwrap_or(name)
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Event {
    Before,
    Permission,
    Completed,
    Failed,
    Ended,
}
impl Event {
    fn post(self) -> bool {
        matches!(self, Self::Completed | Self::Failed | Self::Ended)
    }
}

pub(crate) struct AgentSpec {
    /// The agent ID in `--agent`, MCP launch arguments, records and history.
    pub id: &'static str,
    pub label: &'static str,
    pub events: &'static [(&'static str, Event)],
    pub hooks_path: &'static str,
    /// None uses the shared project JSON MCP file.
    pub mcp_path: Option<&'static str>,
    /// Other project settings files the agent reads that can disable or
    /// replace its hooks; protected like the files Shield writes.
    pub settings_paths: &'static [&'static str],
    /// The Shield-owned file of prefix rules the agent loads, written from the
    /// active policy's Codex prefixes.
    pub prefix_rules_path: Option<&'static str>,
    /// The host cannot ask before execution, so its sessions start in a
    /// configured default mode (deny-asks or allow-asks).
    pub needs_default_mode: bool,
    pub approval_action: &'static str,
    pub approval_notes: bool,
}

/// A resolved host reply, kept semantic until all operations have been decided.
pub(crate) struct Reply {
    pub decision: Decision,
    pub reason: String,
    /// Guidance for the agent, separate from a user-facing permission reason.
    pub agent_context: Option<String>,
}
/// How an Ask or a refusal opens for a person. Hooks launch the installed
/// Shield, so the version that decided a request can differ from a session's.
pub(crate) const SPEAKER: &str = concat!("Shield ", env!("CARGO_PKG_VERSION"), ":");
impl Reply {
    /// The reason in the words an adapter shows a person. Agent context keeps
    /// the plain prefix.
    fn spoken(&self) -> String {
        match self.reason.strip_prefix("Shield:") {
            Some(rest) if self.decision != Decision::Allow => format!("{SPEAKER}{rest}"),
            _ => self.reason.clone(),
        }
    }
}
/// Routine success wording selected by the adapter's presentation contract.
pub(crate) enum AllowNotice {
    Runtime,
    ShieldTool,
}
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Decision {
    Allow,
    Ask,
    Deny,
}

pub(crate) struct Request<'a> {
    pub event: Event,
    pub event_name: &'a str,
    pub tool: &'a str,
    pub input: &'a Value,
    pub tool_id: Option<&'a str>,
    /// Recognized Shield tool name under the host's `shield` alias; the name
    /// alone does not authenticate the server behind that alias.
    pub shield_tool: Option<&'a str>,
    pub session: &'a str,
    pub cwd: std::borrow::Cow<'a, str>,
    pub operation: Option<Value>,
    pub approval: NativeApproval,
    pub context_complete: bool,
    pub working_files: Option<crate::location::WorkingFiles>,
    /// The adapter found no file, process or network effect of its own, so a
    /// host permission request for it is answered allow instead of prompting.
    pub harmless: bool,
    /// The conversation's mode. Shared hook dispatch reads it from per-user
    /// state, never from tool input.
    pub session_mode: crate::review::session_modes::Mode,
}

/// Adapter-owned settings changes and the metadata needed to undo only additions.
pub(crate) struct SettingsUpdate {
    pub source: String,
    pub ownership: Option<Value>,
}

impl AgentSpec {
    /// A conflict between the file's entry and the reviewed one; an entry that
    /// is not a supported connection has no comparable settings.
    fn alias_conflict(
        &self,
        alias: &str,
        actual: Option<&crate::mcp_connections::Transport>,
        reviewed: Option<&crate::mcp_connections::Transport>,
    ) -> crate::review::Error {
        crate::review::Error::McpAliasConflict {
            alias: alias.to_owned(),
            path: self.mcp_file(),
            fields: actual
                .zip(reviewed)
                .map_or_else(Vec::new, |(actual, reviewed)| {
                    actual.differing_fields(reviewed)
                }),
            declared: None,
        }
    }

    /// The project files that register this agent's hooks, MCP servers and
    /// command rules or can turn them off.
    pub(crate) fn settings_files(&self) -> impl Iterator<Item = &'static str> {
        [self.hooks_path, self.mcp_file()]
            .into_iter()
            .chain(self.settings_paths.iter().copied())
            .chain(self.prefix_rules_path)
    }

    /// The project file holding this agent's MCP entries.
    pub(crate) fn mcp_file(&self) -> &'static str {
        self.mcp_path.unwrap_or(".mcp.json")
    }
}

/// Vendor formats and presentation. Policy, authority, aggregation and history stay shared.
pub(crate) trait AgentAdapter: Sync {
    /// Refuse unsupported coexistence before staging native registration edits.
    /// The reader exposes already-planned file contents, including removals.
    fn check_native_setup(
        &self,
        _root: &Path,
        _pending: &dyn Fn(&str) -> Option<Option<String>>,
    ) -> Result<(), crate::review::Error> {
        Ok(())
    }
    /// Historical hook launchers can omit their pinned event only when this
    /// adapter can identify it from a complete native envelope.
    fn accepts_unpinned_hook_events(&self) -> bool {
        false
    }
    /// Adjust the resolved `--project` launch directory when a host runs hooks
    /// from its hook-configuration subdirectory rather than the project root.
    /// Returns an error when the owning project is ambiguous.
    fn hook_launch_dir(
        &self,
        _raw_root: &Path,
        resolved: std::path::PathBuf,
    ) -> Result<std::path::PathBuf, &'static str> {
        Ok(resolved)
    }
    /// The mode reviewed when first connecting to a legacy project.
    fn initial_legacy_default_mode(&self) -> crate::review::integrations::DefaultMode {
        crate::review::integrations::DefaultMode::AllowAsks
    }
    /// Exact earlier event sets whose missing advisory callbacks do not require
    /// an integration upgrade while their registered entry points still match.
    fn historical_hook_profiles(&self) -> &'static [&'static [&'static str]] {
        &[]
    }
    fn allow_reason(&self, notice: AllowNotice) -> &'static str {
        match notice {
            AllowNotice::Runtime => "Shield active project policy permits this request.",
            AllowNotice::ShieldTool => {
                "Shield policy and enrollment changes retain their required user confirmation."
            }
        }
    }
    fn merge_connections(
        &self,
        source: &str,
        previous: &Value,
        desired: &std::collections::BTreeMap<String, crate::mcp_connections::Transport>,
    ) -> Result<SettingsUpdate, crate::review::Error> {
        if !desired.is_empty() || previous.as_object().is_some_and(|p| !p.is_empty()) {
            return Err(crate::review::Error::Invalid(
                "MCP connection projection unsupported",
            ));
        }
        Ok(SettingsUpdate {
            source: source.into(),
            ownership: None,
        })
    }
    /// This adapter's project MCP entries already use the host's project cwd.
    fn portable_mcp_launcher(&self) -> bool {
        false
    }
    fn connection_settings(
        &self,
        source: &str,
        _previous: &Value,
        _aliases: &[String],
    ) -> Result<SettingsUpdate, crate::review::Error> {
        Ok(SettingsUpdate {
            source: source.into(),
            ownership: None,
        })
    }
    /// Decode one host connection without reading files or inferring identity.
    fn connection(
        &self,
        _source: &str,
        _alias: &str,
    ) -> Result<Option<crate::mcp_connections::Transport>, crate::review::Error> {
        Err(crate::review::Error::Invalid(
            "MCP connection mapping unsupported",
        ))
    }
    /// Observe supported host MCP settings with source and freshness evidence.
    fn discover_mcp(
        &self,
        _root: &Path,
        _cwd: &Path,
    ) -> Result<Option<mcp_scopes::Observation>, crate::review::Error> {
        Ok(None)
    }

    /// Reject known competing MCP aliases without modifying other host scopes.
    fn check_mcp_scopes(
        &self,
        _root: &Path,
        _cwd: &Path,
        _alias: &str,
    ) -> Result<(), crate::review::Error> {
        Err(crate::review::Error::Invalid(
            "MCP scope verification unsupported",
        ))
    }

    /// Best-effort CLI discovery for init defaults; never executes the agent.
    /// Adapters without local CLI discovery remain unselected.
    fn is_installed(&self, _search_path: &[std::path::PathBuf]) -> bool {
        false
    }
    /// The host's hook schema is representable by the publisher.
    fn supports_published_hooks(&self) -> bool {
        false
    }
    /// Hub can reconcile the files written by a direct Shield installation.
    fn supports_hub_handover(&self) -> bool {
        self.supports_published_hooks()
    }
    /// Whether the publisher can publish this host's native MCP tool approval settings.
    #[cfg_attr(
        windows,
        allow(
            dead_code,
            reason = "publisher definitions are rendered only off Windows"
        )
    )]
    fn supports_published_permissions(&self) -> bool {
        false
    }
    /// Portable publisher hook settings, with timeout measured in seconds.
    #[cfg_attr(
        windows,
        allow(
            dead_code,
            reason = "publisher definitions are rendered only off Windows"
        )
    )]
    fn published_hook(&self, command: &str) -> Option<Value> {
        let group = self.hook_group(command);
        let (matcher, settings) = (&group["matcher"], &group["hooks"][0]);
        (matcher.is_string()
            && settings["timeout"].is_u64()
            && settings["statusMessage"].is_string()
            && group
                == serde_json::json!({"matcher":matcher,"hooks":[{
                "type":"command","command":command,"timeout":settings["timeout"],
                "statusMessage":settings["statusMessage"]}]}))
        .then(|| {
            serde_json::json!({"matcher":matcher,"command":command,
                "timeout":settings["timeout"],"status_message":settings["statusMessage"]})
        })
    }
    /// Known native releases that advertise forms without a human-facing UI.
    fn native_forms_unavailable(&self, _version: Option<&str>) -> bool {
        false
    }
    fn review(&self) -> &'static dyn review::ReviewAdapter {
        review::resolve(None)
    }
    /// Vendor-emitted MCP session metadata, never client display-name inference.
    fn mcp_session<'a>(&self, _metadata: &'a serde_json::Map<String, Value>) -> Option<&'a str> {
        None
    }
    fn spec(&self) -> &'static AgentSpec;
    /// Normalize modeled operations and reject malformed mapped input. Shared
    /// native dispatch delegates unmodeled internal tools to host permissions;
    /// encoded MCP calls must retain their connection mapping and validation.
    fn request<'a>(&self, host: &'a Value) -> Option<Request<'a>>;
    /// Hosts without an event field use the event pinned in the installed command.
    fn request_for_event<'a>(&self, host: &'a Value, _event: Event) -> Option<Request<'a>> {
        self.request(host)
    }
    fn request_for_project<'a>(
        &self,
        host: &'a Value,
        event: Event,
        _project: &Path,
    ) -> Option<Request<'a>> {
        self.request_for_event(host, event)
    }
    fn invalid_input_guidance(&self) -> Option<&'static str> {
        None
    }
    /// How an agent on this host can run a command against an already-approved
    /// write folder so Shield decides it like a project command.
    fn approved_folder_recovery(&self, folder: &str, posix: bool) -> String {
        if posix {
            format!(
                "Run the command with that folder as its working directory, for example `cd '{folder}' && ...` in the same command, or use a declared directory option, so Shield decides it like a project command."
            )
        } else {
            "Run the command with that folder as its working directory through the host or use a declared directory option, so Shield decides it like a project command."
                .to_owned()
        }
    }
    /// The folder the host started the session in, from hook input or
    /// environment the host sets and the agent cannot change. Hosts without
    /// one keep the project their hook command names.
    fn session_dir(
        &self,
        _host: &Value,
        _env: &dyn Fn(&str) -> Option<std::ffi::OsString>,
    ) -> Option<std::path::PathBuf> {
        None
    }
    fn working_files(&self, host: &Value, project: &Path) -> crate::location::WorkingFiles;
    /// Read roots the hook admits that a preview can verify without the host's
    /// envelope, such as session output the previewed request names.
    fn preview_read_roots(&self, _project: &Path, _request: &str) -> Vec<std::path::PathBuf> {
        Vec::new()
    }
    fn working_file_categories(&self) -> &'static [&'static str] {
        &[]
    }
    fn approval(&self, event: Event) -> NativeApproval;
    /// Extra agent guidance for communicating one relevant uninstalled pack.
    /// Shared feedback selects the candidate and retains proposal authority.
    fn pack_offer_instruction(&self) -> Option<&'static str> {
        Some(
            "Pack installation requires the apply prompt's approval; chat and question-tool answers cannot approve it. Declining or cancelling leaves the pack uninstalled; do not retry.",
        )
    }
    fn reply(&self, event: Event, reply: &Reply) -> Value;
    /// Host-delegated abstention when Shield neither denies nor auto-approves.
    /// Hosts that treat an empty pre-tool reply `{}` as a denial override this
    /// with their native pass-through decision.
    fn abstain(&self, _event: Event) -> Value {
        serde_json::json!({})
    }
    /// Whether explicit policy's matched Allow answers the host's prompt. Other
    /// hosts get the neutral reply and apply their own permissions.
    fn approves_policy_allow(&self) -> bool {
        false
    }
    fn completion(&self, event: &str, note: Option<&str>) -> Value;
    fn hook_group(&self, command: &str) -> Value;
    /// A native argv hook when the host supports launching without a shell.
    /// Other hosts use the platform's quoted command-string launcher.
    fn direct_hook_group(&self, _binary: &Path, _root: &Path, _event: &str) -> Option<Value> {
        None
    }
    fn capture_hooks(
        &self,
        source: Option<&str>,
        expected: &setup::HookGroups,
    ) -> Result<setup::HookGroups, crate::review::Error>;
    fn merge_hooks(
        &self,
        source: Option<&str>,
        previous: &setup::HookGroups,
        desired: &setup::HookGroups,
    ) -> Result<String, crate::review::Error>;
    /// Explicitly reviewed replacement of recognizable conflicting Shield hooks.
    fn repair_hooks(
        &self,
        _source: Option<&str>,
        _desired: &setup::HookGroups,
    ) -> Result<String, crate::review::Error> {
        Err(crate::review::Error::Invalid(
            "hook reconciliation is unavailable for this adapter",
        ))
    }
    /// Exact same-binary location maintenance; never broad hook adoption.
    fn migrate_hooks(
        &self,
        _source: &str,
        _permitted: &setup::PortableHookGroups,
        _desired: &setup::HookGroups,
    ) -> Result<Option<String>, crate::review::Error> {
        Ok(None)
    }
    /// Rewrite only a known old launcher, retaining every permission field.
    fn portable_mcp_entry(
        &self,
        _source: &str,
        _binary: &Path,
        _roots: &[&Path],
    ) -> Result<Option<String>, crate::review::Error> {
        Ok(None)
    }
    fn repair_mcp(
        &self,
        before: Option<&str>,
        desired: Option<&str>,
    ) -> Result<String, crate::review::Error> {
        self.merge_mcp(before, None, desired)
    }
    /// An exact compatible launcher another publisher retains. Setup reviews
    /// and checks it, but never rewrites or removes it.
    fn borrow_mcp_entry(
        &self,
        _source: &str,
        _binary: &Path,
        _root: &Path,
    ) -> Result<Option<String>, crate::review::Error> {
        Ok(None)
    }
    /// Reconcile adapter settings; `approved` lists the Shield tools allowed
    /// without asking when installing, and is `None` when removing.
    fn merge_settings(
        &self,
        source: Option<&str>,
        _owned: Option<&Value>,
        _approved: Option<&[String]>,
    ) -> Result<SettingsUpdate, crate::review::Error> {
        Ok(SettingsUpdate {
            source: source.unwrap_or_default().into(),
            ownership: None,
        })
    }
    /// The MCP server entry, approving `approved` tools where the entry holds approvals.
    fn mcp_entry(&self, binary: &Path, root: &Path, approved: &[String]) -> String;
    /// Inspect configuration without merging or claiming ownership; malformed
    /// input is an error, distinct from an absent Shield entry.
    fn has_mcp_entry(&self, source: &str) -> Result<bool, crate::review::Error>;
    /// The prefix rules file for `prefixes`, None when there are none to write.
    fn prefix_rules(
        &self,
        _prefixes: &[crate::policy::rules::agent_outputs::CodexPrefix],
    ) -> Option<String> {
        None
    }
    /// Whether an existing prefix rules file carries Shield's generated header.
    fn owns_prefix_rules(&self, _source: &str) -> bool {
        false
    }
    /// Whether an existing prefix rules file already says what `rendered` does.
    fn same_prefix_rules(&self, existing: Option<&str>, rendered: Option<&str>) -> bool {
        existing == rendered
    }
    fn merge_mcp(
        &self,
        before: Option<&str>,
        old: Option<&str>,
        new: Option<&str>,
    ) -> Result<String, crate::review::Error>;
    fn diagnose(
        &self,
        hooks: Option<&str>,
        owned: &setup::HookGroups,
        extra: Option<&str>,
        diagnostics: &mut Vec<&'static str>,
    ) -> Result<(), crate::review::Error>;

    /// Inspect published callback coverage and loading controls independently
    /// of the MCP tool permission settings owned by the publisher.
    fn diagnose_published_hooks(
        &self,
        hooks: Option<&str>,
        expected: &setup::HookGroups,
        extra: Option<&str>,
        diagnostics: &mut Vec<&'static str>,
    ) -> Result<(), crate::review::Error> {
        self.diagnose(hooks, expected, extra, diagnostics)
    }

    fn event(&self, name: &str) -> Option<Event> {
        self.spec()
            .events
            .iter()
            .find(|(n, _)| *n == name)
            .map(|(_, e)| *e)
    }

    fn input_event(&self, host: &Value) -> Option<Event> {
        self.event(text(&host["hook_event_name"], 128)?)
    }
    fn input_event_for(&self, host: &Value, _expected: Event) -> Option<Event> {
        self.input_event(host)
    }
}

fn mcp_operation(tool: &str, input: &Value) -> Option<Value> {
    let (alias, name) = tool.strip_prefix("mcp__")?.split_once("__")?;
    if !crate::mcp_connections::valid_name(alias)
        || name.is_empty()
        || name.len() > 128
        || !input.is_object()
    {
        return None;
    }
    Some(serde_json::json!({"kind":"mcp","alias":alias,"tool":name,"arguments":input}))
}

pub(crate) use crate::mcp_connections::reserved_mcp_alias;

pub(crate) fn mcp_namespace(agent: &str, alias: &str) -> Result<String, crate::review::Error> {
    crate::mcp_connections::mcp_namespace(agent, alias).map_err(crate::review::Error::Invalid)
}

/// Whether one of the project's own `connections`, enabled or not, is the
/// server `agent` calls as `namespace`.
pub(crate) fn manages_mcp_namespace(
    connections: &crate::mcp_connections::Connections,
    agent: &str,
    namespace: &str,
) -> bool {
    connections
        .values()
        .filter_map(|connection| connection.agents.get(agent))
        .any(|alias| mcp_namespace(agent, alias).is_ok_and(|encoded| encoded == namespace))
}

/// Refuse aliases that can collapse into the same encoded tool namespace or
/// consume the `__` delimiter. Never pick a connection by a similar name.
pub(crate) fn unambiguous_mcp_alias<'a>(
    agent: &str,
    alias: &str,
    aliases: impl Iterator<Item = &'a str>,
) -> Result<(), crate::review::Error> {
    mcp_namespace(agent, alias)?;
    noncolliding_mcp_alias(agent, alias, aliases)
}

/// Unsupported spellings receive no policy, but only actual competing aliases
/// prevent their calls from returning to host permissions.
pub(crate) fn noncolliding_mcp_alias<'a>(
    agent: &str,
    alias: &str,
    aliases: impl Iterator<Item = &'a str>,
) -> Result<(), crate::review::Error> {
    if aliases
        .filter(|other| *other != alias)
        .any(|other| mcp_aliases_collide(agent, alias, other))
    {
        return Err(crate::review::Error::Invalid(
            "ambiguous MCP server aliases; resolve colliding configured aliases for this host before retrying",
        ));
    }
    Ok(())
}

/// Conservative collision evidence only; this never identifies a supported
/// connection or grants permission for an unsupported spelling.
fn mcp_aliases_collide(agent: &str, left: &str, right: &str) -> bool {
    let collision_key = |alias: &str| {
        mcp_namespace(agent, alias).unwrap_or_else(|_| {
            alias
                .chars()
                .map(|c| {
                    if c.is_ascii_alphanumeric() || c == '_' {
                        c.to_ascii_lowercase()
                    } else {
                        '_'
                    }
                })
                .collect::<String>()
        })
    };
    let left = collision_key(left);
    let right = collision_key(right);
    left == right
        || left == format!("{right}_")
        || left.starts_with(&format!("{right}__"))
        || right == format!("{left}_")
        || right.starts_with(&format!("{left}__"))
}

fn text(value: &Value, max: usize) -> Option<&str> {
    value
        .as_str()
        .filter(|s| !s.is_empty() && s.len() <= max && !s.contains('\0'))
}

fn optional<'a, T>(
    value: Option<&'a Value>,
    parse: impl FnOnce(&'a Value) -> Option<T>,
) -> Result<Option<T>, ()> {
    value.map(|value| parse(value).ok_or(())).transpose()
}

fn envelope<'a>(host: &'a Value, adapter: &dyn AgentAdapter) -> Option<Request<'a>> {
    let event_name = text(&host["hook_event_name"], 128)?;
    let event = adapter.event(event_name)?;
    let tool_id = match host.get("tool_use_id") {
        Some(value) => Some(text(value, 128)?),
        None if event == Event::Permission => None,
        None => return None,
    };
    let cwd = text(&host["cwd"], 4096)?;
    Path::new(cwd).is_absolute().then_some(())?;
    Some(Request {
        event,
        event_name,
        tool: text(&host["tool_name"], 128)?,
        input: &host["tool_input"],
        tool_id,
        shield_tool: text(&host["tool_name"], 128)?
            .strip_prefix("mcp__shield__")
            .filter(|name| crate::review::mcp::is_tool(name)),
        session: text(&host["session_id"], 4096)?,
        cwd: cwd.into(),
        operation: None,
        approval: adapter.approval(event),
        context_complete: true,
        working_files: None,
        harmless: false,
        session_mode: crate::review::session_modes::Mode::Default,
    })
}

fn absolute(path: &str, host: &Value) -> Option<String> {
    if Path::new(path).is_absolute() {
        return Some(path.to_owned());
    }
    Path::new(text(&host["cwd"], 4096)?)
        .join(path)
        .to_str()
        .map(str::to_owned)
}
