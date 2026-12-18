//! Claude Code and Codex command-hook projections. Native input stays in memory.

use super::{Coverage, Kind, Outcome, Source, Span, derived_id, model_id, storage::Store};
use crate::workspaces::Result;
#[cfg(target_os = "macos")]
use crate::workspaces::{self, Error};
use serde::Deserialize;
use serde_json::Value;
use std::path::Path;

#[derive(Deserialize)]
struct Event {
    session_id: String,
    prompt_id: Option<String>,
    turn_id: Option<String>,
    hook_event_name: String,
    agent_id: Option<String>,
    agent_type: Option<String>,
    tool_use_id: Option<String>,
    tool_name: Option<String>,
    // Tool schemas vary. Only the matching tool's metadata is projected.
    #[serde(default)]
    tool_input: Value,
    #[serde(default)]
    tool_response: Value,
    model: Option<String>,
    to_model: Option<String>,
    duration_ms: Option<u64>,
    is_interrupt: Option<bool>,
    #[cfg(target_os = "macos")]
    transcript_path: Option<std::path::PathBuf>,
    #[cfg(target_os = "macos")]
    agent_transcript_path: Option<std::path::PathBuf>,
}

#[cfg(target_os = "macos")]
#[derive(Clone, Copy, Debug, clap::ValueEnum)]
pub enum Host {
    Claude,
    Codex,
}

// Only the macOS CLI exposes the host; other platforms exercise the private
// native-event projection without publishing a hook command.
#[cfg(not(target_os = "macos"))]
#[derive(Clone, Copy)]
enum Host {
    Claude,
    Codex,
}

impl Host {
    fn name(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::Codex => "codex",
        }
    }
}

/// How long a native hook waits for the trace store before losing its event.
/// Hosts stop a command hook after a few seconds; Hub publishes 5 s.
#[cfg(target_os = "macos")]
const LOCK_PATIENCE: std::time::Duration = std::time::Duration::from_secs(2);

/// The Hub execution a native hook ran under, verified once. `anchor` is the
/// execution's recorded process found in the hook's ancestry, or none for an
/// execution that is not an agent.
#[cfg(target_os = "macos")]
#[derive(Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
struct HookHost {
    owner: String,
    anchor: Option<crate::execution::process::model::Native>,
}

#[cfg(target_os = "macos")]
pub(crate) fn observe(root: &Path, host: Host) -> Result<()> {
    use std::io::Read as _;
    const MAX_INPUT: usize = 1024 * 1024;

    super::storage::wait_for_lock_until(std::time::Instant::now() + LOCK_PATIENCE);
    let settings = super::settings(root)?;
    if settings.disabled {
        return Ok(());
    }
    let caller = workspaces::closure::caller::Caller::current();
    // The registry is read at most once, only when the trace store cannot answer.
    let mut state = None;
    let hints = workspaces::closure::caller::Hints::inherited();
    let execution = hosting_agent(root, &caller, hints.execution(), &mut state)?;
    let mut input = Vec::new();
    std::io::stdin()
        .take((MAX_INPUT + 1) as u64)
        .read_to_end(&mut input)?;
    if input.len() > MAX_INPUT {
        if let Some(execution) = &execution {
            let _ = dropped(root, execution, host);
        }
        return Err(Error::new(
            "trace_hook_limit",
            "Native trace event exceeded its input limit",
        ));
    }
    let event = serde_json::from_slice::<Event>(&input).map_err(|_| {
        if let Some(execution) = &execution {
            let _ = dropped(root, execution, host);
        }
        Error::new("trace_hook_input", "Native trace event was invalid")
    })?;
    let claude = matches!(host, Host::Claude)
        .then(super::native_sessions::claude_process)
        .flatten();
    // The native read is outside both Hub's registry lock and the trace lock.
    // It never resumes a thread or changes a turn. Tool callbacks use the
    // already-registered session and do not incur a proxy process per tool.
    let has_evidence = matches!(host, Host::Codex)
        && matches!(
            event.hook_event_name.as_str(),
            "SessionStart" | "Stop" | "Interrupt" | "SessionEnd"
        )
        && identifier(&event.session_id).is_some();
    let native = has_evidence
        .then(|| super::codex::observe(&event.session_id, event.hook_event_name == "Stop"))
        .and_then(Result::ok);
    let execution = if let Some(execution) = execution {
        execution
    } else {
        external_session(root, &event, host, settings.tags, || {
            let here = match &native {
                Some(native) => Some(native.cwd.clone()),
                None if claude.is_some() && event.hook_event_name == "SessionStart" => {
                    std::env::current_dir().ok()
                }
                None => None,
            };
            here.map_or(Ok(None), |here| registered(root, &mut state, &here))
        })?
    };
    if event.hook_event_name == "SessionStart"
        && let Some(process) = claude
        && let Some(store) = Store::open(root, false)?
        && let Some(owner) = store.read(&execution)?
        && owner.agent == "claude"
    {
        super::native_sessions::bind(&store, &owner, process)?;
    }
    let observed = record(root, &execution, &event, host).and_then(|()| {
        if matches!(host, Host::Claude)
            && let Some(main) = &event.transcript_path
        {
            let (agent, path) = event
                .agent_transcript_path
                .as_ref()
                .map_or((None, main), |path| (event.agent_id.as_deref(), path));
            super::claude::capture(root, &execution, &event.session_id, agent, main, path)?;
        }
        // A resumed Codex thread can move to another checkout, so every
        // snapshot must still name the workspace its owner was recorded in.
        if let Some(native) = native
            && let Some(workspace) = registered(root, &mut state, &native.cwd)?
        {
            codex_evidence(root, &execution, &workspace, &event, native)?;
        }
        Ok(())
    });
    if observed.is_err() {
        let _ = dropped(root, &execution, host);
    }
    observed
}

/// The agent execution Hub started that hosts this hook. Hub names it in the
/// environment of every agent it starts, so without that name the hook
/// belongs to an agent Hub did not start and the registry is not read. The
/// name is only a key: the answer is verified against the registry once and
/// kept in the trace store, tied to a process in this hook's ancestry.
#[cfg(target_os = "macos")]
fn hosting_agent(
    root: &Path,
    caller: &workspaces::closure::caller::Caller,
    hint: Option<&str>,
    state: &mut Option<workspaces::model::Registry>,
) -> Result<Option<String>> {
    let Some(hint) = hint else {
        return Ok(None);
    };
    let key = derived_id(&format!("hook-host\0{hint}"));
    // An entry this Hub cannot read, in a newer format or damaged, is a miss
    // the registry answers. Failing on it would lose every later event of
    // that agent, since nothing else rewrites the entry.
    let known = match Store::open(root, false)? {
        Some(store) => store.index::<HookHost>("hook-host", &key).ok().flatten(),
        None => None,
    };
    if let Some(known) = known.filter(|known| known.owner == hint) {
        // `record` accepts events only for an incomplete owner whose Hub
        // terminal still holds its lease, so a finished execution whose
        // anchor outlives it gains nothing from a hit.
        match known.anchor {
            None => return Ok(None),
            Some(anchor) if caller.descends_from(&anchor) => return Ok(Some(known.owner)),
            Some(_) => {}
        }
    }
    let state = loaded(root, state)?;
    let found = caller.direct_agent_anchor(state);
    let anchor = match &found {
        Some((id, anchor)) if id == hint => Some(anchor.clone()),
        // A retired or finished execution never runs again, and one that is
        // not an agent never becomes one, so processes that outlive their
        // agent, such as a terminal multiplexer, stop reading the registry.
        None if state
            .executions
            .executions
            .get(hint)
            .is_none_or(|execution| {
                execution.phase.terminal() || execution.agent_kind.is_none()
            }) =>
        {
            None
        }
        // Nothing verified to remember.
        _ => return Ok(found.map(|(id, _)| id)),
    };
    if let Some(store) = Store::open(root, true)? {
        let owner = hint.to_owned();
        // The entry only saves work. A write refused to preserve an entry in
        // a newer format leaves this answer, verified above, unchanged.
        let _ = store.write_index("hook-host", &key, &HookHost { owner, anchor });
    }
    Ok(found.map(|(id, _)| id))
}

#[cfg(target_os = "macos")]
fn loaded<'a>(
    root: &Path,
    state: &'a mut Option<workspaces::model::Registry>,
) -> Result<&'a workspaces::model::Registry> {
    if state.is_none() {
        *state = Some(workspaces::storage::Store::snapshot(root)?);
    }
    Ok(state.as_ref().expect("loaded registry"))
}

/// The registered workspace whose checkout holds `here`, if it is present.
#[cfg(target_os = "macos")]
fn registered(
    root: &Path,
    state: &mut Option<workspaces::model::Registry>,
    here: &Path,
) -> Result<Option<String>> {
    let Ok(here) = here.canonicalize() else {
        return Ok(None);
    };
    let state = loaded(root, state)?;
    Ok(workspaces::select_registered(state, &here)
        .ok()
        .filter(|workspace| {
            workspaces::storage::verify(&state.workspaces[workspace].checkout).is_ok()
        }))
}

/// The session ID for a host Hub did not start. Only native evidence of a
/// registered workspace, found by `workspace` while the session has no record,
/// creates one; other events need an existing record.
#[cfg(target_os = "macos")]
fn external_session(
    root: &Path,
    event: &Event,
    host: Host,
    tags: super::Tags,
    workspace: impl FnOnce() -> Result<Option<String>>,
) -> Result<String> {
    let project = workspaces::storage::root_id(root)?;
    let id = derived_id(&format!(
        "native-session\0{project}\0{}\0{}",
        host.name(),
        event.session_id
    ));
    if let Some(store) = Store::open(root, false)?
        && let Some(mut session) = store.read(&id)?
    {
        if event.hook_event_name == "SessionStart" && session.outcome != Outcome::Incomplete {
            session.outcome = Outcome::Incomplete;
            session.ended_at = None;
            session.elapsed_ms = None;
            session.stop_observed = false;
            store.write(&session)?;
        }
        return Ok(id);
    }
    // The registry is read without holding the trace store.
    if let Some(workspace) = workspace()? {
        let store = Store::open(root, true)?.expect("created trace store");
        if store.read(&id)?.is_none() {
            let mut session =
                Span::session(id.clone(), project, &workspace, host.name(), Source::Native);
            session.tags = tags;
            session.activity_coverage = Coverage::Partial;
            store.write(&session)?;
        }
    }
    Ok(id)
}

#[cfg(target_os = "macos")]
fn codex_evidence(
    root: &Path,
    execution: &str,
    workspace: &str,
    event: &Event,
    native: super::codex::Snapshot,
) -> Result<()> {
    let Some(store) = Store::open(root, false)? else {
        return Ok(());
    };
    let Some(mut owner) = store.read(execution)? else {
        return Ok(());
    };
    if owner.agent != "codex" || owner.workspace_id != workspace || owner.kind != Kind::Session {
        return Ok(());
    }
    if native.tokens != super::Tokens::default() {
        owner.tokens = native.tokens;
        // The service returns estimated thread-wide billing-route groups,
        // not a sealed turn interval or every provider counter.
        owner.token_coverage = Coverage::Partial;
        owner.observed_model = native.model.or(owner.observed_model);
        owner.measurement = Some(super::Measurement {
            source: super::MeasurementSource::CodexEstimatedThreadUsage,
            granularity: super::Granularity::Session,
            estimated: true,
            producer: native.producer.clone(),
        });
    }
    for (model, tokens) in native.by_model {
        let id = derived_id(&format!("codex-model-usage\0{execution}\0{model}"));
        let mut span = child(&owner, id, Some(owner.id.clone()), Kind::Measurement);
        span.observed_model = Some(model);
        span.tokens = tokens;
        span.token_coverage = Coverage::Partial;
        span.measurement = Some(super::Measurement {
            source: super::MeasurementSource::CodexEstimatedThreadUsage,
            granularity: super::Granularity::Session,
            estimated: true,
            producer: native.producer.clone(),
        });
        span.outcome = Outcome::Completed;
        span.ended_at = Some(span.started_at);
        store.write(&span)?;
    }
    codex_items(&store, &owner, event, native.items)?;
    store.write(&owner)
}

#[cfg(target_os = "macos")]
fn codex_items(store: &Store, owner: &Span, event: &Event, items: Vec<Value>) -> Result<()> {
    let execution = &owner.id;
    for row in items {
        let item = &row["item"];
        if item["type"] == "mcpToolCall"
            && item["server"] == "hub"
            && matches!(item["tool"].as_str(), Some("agent_start" | "agent_run"))
            && let (Some(call), Some(turn)) = (
                item["id"].as_str().and_then(identifier),
                row["turnId"].as_str().and_then(identifier),
            )
        {
            let id = observation_id(execution, &event.session_id, "tool", call);
            let parent = observation_id(execution, &event.session_id, "turn", turn);
            let mut span = child(owner, id.clone(), Some(parent), Kind::McpTool);
            span.server = Some("hub".into());
            span.tool = model_id(item["tool"].as_str());
            span.outcome = match item["status"].as_str() {
                Some("completed") => Outcome::Completed,
                Some("failed") => Outcome::Failed,
                _ => Outcome::Incomplete,
            };
            store_event(store, span)?;
            if item["status"] == "completed" {
                link_hub_result(store, owner, &id, &item["result"])?;
            }
            continue;
        }
        if item["type"] != "collabAgentToolCall"
            || item["tool"] != "spawnAgent"
            || item["senderThreadId"].as_str() != Some(&event.session_id)
        {
            continue;
        }
        let (Some(call), Some(turn), Some(receivers)) = (
            item["id"].as_str().and_then(identifier),
            row["turnId"].as_str().and_then(identifier),
            item["receiverThreadIds"]
                .as_array()
                .filter(|ids| ids.len() <= 32),
        ) else {
            continue;
        };
        let parent = observation_id(execution, &event.session_id, "turn", turn);
        let id = observation_id(execution, &event.session_id, "tool", call);
        let mut launch = child(owner, id.clone(), Some(parent), Kind::Request);
        launch.tool = Some("spawnAgent".into());
        launch.outcome = match item["status"].as_str() {
            Some("completed") => Outcome::Completed,
            Some("failed") => Outcome::Failed,
            Some("interrupted") => Outcome::Interrupted,
            _ => Outcome::Incomplete,
        };
        store_event(store, launch)?;
        for receiver in receivers
            .iter()
            .filter_map(Value::as_str)
            .filter_map(identifier)
        {
            let child_id = observation_id(execution, &event.session_id, "subagent", receiver);
            // A native call's explicit receiver identity is stronger than a
            // session/turn-only hook parent. No prompt comparison is involved.
            let parent_span_id = Some(id.clone());
            let span = match store.read(&child_id)? {
                // Every stop replays the recent items, so most links already exist.
                Some(span) if span.parent_span_id == parent_span_id => continue,
                Some(span) => Span {
                    parent_span_id,
                    ..span
                },
                None => child(owner, child_id, parent_span_id, Kind::Subagent),
            };
            store.write(&span)?;
        }
    }
    Ok(())
}

#[cfg(target_os = "macos")]
fn dropped(root: &Path, execution: &str, host: Host) -> Result<()> {
    if let Some(store) = Store::open(root, false)?
        && let Some(mut owner) = store.read(execution)?
        && owner.agent == host.name()
    {
        owner.dropped_observations = owner.dropped_observations.saturating_add(1);
        store.write(&owner)?;
    }
    Ok(())
}

fn record(root: &Path, execution: &str, event: &Event, host: Host) -> Result<()> {
    let Some(store) = Store::open(root, false)? else {
        return Ok(());
    };
    let Some(mut owner) = store.read(execution)? else {
        return Ok(());
    };
    if owner.agent != host.name()
        || owner.outcome != Outcome::Incomplete
        || (owner.source != Source::Native && !store.active(execution)?)
    {
        return Ok(());
    }
    let Some(session) = identifier(&event.session_id) else {
        return Ok(());
    };
    if event.hook_event_name == "SessionEnd" && owner.source == Source::Native {
        owner.outcome = Outcome::Completed;
        owner.ended_at = Some(crate::workspaces::model::now());
        return store.write(&owner);
    }
    let prompt = match host {
        Host::Claude => event.prompt_id.as_deref(),
        Host::Codex => event.turn_id.as_deref(),
    }
    .and_then(identifier);
    if matches!(
        event.hook_event_name.as_str(),
        "SessionStart" | "PostModelSwitch"
    ) {
        if let Some(model) = model_id(event.to_model.as_deref().or(event.model.as_deref())) {
            owner.observed_model = Some(model);
        }
        owner.activity_coverage = Coverage::Partial;
        return store.write(&owner);
    }

    let turn = prompt.map(|prompt| observation_id(execution, session, "turn", prompt));
    let parent = if owner.kind == Kind::Turn {
        Some(owner.id.clone())
    } else {
        turn.clone()
    };
    let agent = event
        .agent_id
        .as_deref()
        .and_then(identifier)
        .map(|id| observation_id(execution, session, "subagent", id));
    match event.hook_event_name.as_str() {
        "UserPromptSubmit" | "Stop" | "Interrupt" if owner.kind == Kind::Session => {
            if let Some(id) = turn {
                let mut span = child(&owner, id, Some(owner.id.clone()), Kind::Turn);
                if event.hook_event_name == "Interrupt" {
                    span.outcome = Outcome::Interrupted;
                }
                span.stop_observed = event.hook_event_name == "Stop";
                span.observed_model = model_id(event.model.as_deref());
                store_event(&store, span)?;
            }
        }
        "SubagentStart" | "SubagentStop" => {
            if let Some(id) = agent {
                let mut span = child(&owner, id, parent, Kind::Subagent);
                span.agent_type = model_id(event.agent_type.as_deref());
                span.observed_model = model_id(event.model.as_deref());
                // A later hook can continue this subagent after a stop callback.
                span.stop_observed = event.hook_event_name == "SubagentStop";
                store_event(&store, span)?;
            }
        }
        "PostToolUse" | "PostToolUseFailure" => {
            let Some(span) = tool_span(&owner, event, host, agent.or(parent)) else {
                return Ok(());
            };
            let completed = span.outcome == Outcome::Completed;
            let launch_tool = span.server.as_deref() == Some("hub")
                && matches!(span.tool.as_deref(), Some("agent_start" | "agent_run"));
            let tool_id = span.id.clone();
            store_event(&store, span)?;
            if launch_tool && completed {
                link_hub_result(&store, &owner, &tool_id, &event.tool_response)?;
            }
        }
        _ => return Ok(()),
    }
    if owner.activity_coverage == Coverage::Unknown {
        owner.activity_coverage = Coverage::Partial;
        store.write(&owner)?;
    }
    Ok(())
}

fn tool_span(owner: &Span, event: &Event, host: Host, parent: Option<String>) -> Option<Span> {
    let id = event.tool_use_id.as_deref().and_then(identifier)?;
    let name = event.tool_name.as_deref()?;
    let id = observation_id(&owner.id, &event.session_id, "tool", id);
    let mut span = if matches!(host, Host::Claude) && name == "Skill" {
        let skill = model_id(event.tool_input["skill"].as_str())?;
        let mut span = child(owner, id, parent, Kind::Skill);
        span.skill = Some(skill);
        span
    } else {
        let (server, tool) = name
            .strip_prefix("mcp__")
            .and_then(|name| name.split_once("__"))?;
        let (server, tool) = (model_id(Some(server))?, model_id(Some(tool))?);
        let mut span = child(owner, id, parent, Kind::McpTool);
        span.server = Some(server);
        span.tool = Some(tool);
        span
    };
    span.observed_model = model_id(event.model.as_deref());
    let codex_mcp_error = matches!(host, Host::Codex)
        && span.kind == Kind::McpTool
        && event.tool_response["isError"].as_bool() == Some(true);
    let failed = event.hook_event_name == "PostToolUseFailure" || codex_mcp_error;
    span.outcome = if failed && event.is_interrupt == Some(true) {
        Outcome::Interrupted
    } else if failed {
        Outcome::Failed
    } else {
        Outcome::Completed
    };
    if let Some(duration) = event.duration_ms {
        span.elapsed_ms = Some(duration);
        span.ended_at = Some(span.started_at);
        span.started_at = span.started_at.saturating_sub(duration / 1000);
    }
    Some(span)
}

fn identifier(value: &str) -> Option<&str> {
    crate::features::reporting::model_label(value).then_some(value)
}

pub(super) fn observation_id(execution: &str, session: &str, kind: &str, id: &str) -> String {
    // Hash identity components only, with boundaries independent of host strings.
    derived_id(&format!("native\0{execution}\0{session}\0{kind}\0{id}"))
}

pub(super) fn child(owner: &Span, id: String, parent_span_id: Option<String>, kind: Kind) -> Span {
    Span {
        parent_span_id,
        owner_span_id: Some(owner.id.clone()),
        source: Source::Native,
        ..owner.child(id, kind)
    }
}

/// The native MCP result carries Hub's explicit operation/span identity. Tool
/// arguments and text summaries cannot establish this edge. The default Hub
/// server name is required; an arbitrary tool called `agent_start` is not Hub.
fn link_hub_result(store: &Store, owner: &Span, tool: &str, result: &Value) -> Result<()> {
    let envelope = result.get("structuredContent").unwrap_or(result);
    if envelope["version"] != 2 || envelope["ok"] != true {
        return Ok(());
    }
    let data = &envelope["data"];
    let Some(id) = data["span_id"]
        .as_str()
        .or_else(|| data["execution"].as_str())
    else {
        return Ok(());
    };
    if !crate::workspaces::model::valid_id(id) {
        return Ok(());
    }
    let Some(mut launched) = store.read(id)? else {
        return Ok(());
    };
    if launched.kind == Kind::Turn
        && let Some(parent) = &launched.parent_span_id
    {
        let Some(session) = store.read(parent)? else {
            return Ok(());
        };
        launched = session;
    }
    if launched.kind != Kind::Session
        || launched.project_id != owner.project_id
        || !matches!(launched.source, Source::HubTerminal | Source::HubRelay)
        || launched.id == owner.id
        || data["workspace_id"].as_str() != Some(&launched.workspace_id)
    {
        return Ok(());
    }
    if launched.trace_id == owner.trace_id {
        if launched.parent_span_id.is_none()
            || launched.parent_span_id.as_deref() == Some(&owner.id)
        {
            launched.parent_span_id = Some(tool.to_owned());
            store.write(&launched)?;
        }
        return Ok(());
    }
    if launched.trace_id != launched.id || launched.parent_span_id.is_some() {
        return Ok(());
    }
    // A durable alias joins all existing and concurrent descendants without a
    // project-wide scan. Old trace IDs continue to resolve after reconciliation.
    store.write_index("trace-alias", &launched.id, &owner.trace_id)?;
    launched.trace_id.clone_from(&owner.trace_id);
    launched.parent_span_id = Some(tool.to_owned());
    let (tags, omitted) = launched.tags.with_fallbacks(Some(&owner.tags), None);
    launched.tags = tags;
    launched.omitted_tags = launched.omitted_tags.saturating_add(omitted);
    store.write(&launched)
}

pub(super) fn store_event(store: &Store, mut observed: Span) -> Result<()> {
    if observed.outcome != Outcome::Incomplete && observed.ended_at.is_none() {
        // A completion without a start is evidence of use, with unknown duration.
        observed.ended_at = Some(observed.started_at);
    }
    if let Some(existing) = store.read(&observed.id)? {
        let mut merged = existing.clone();
        merged.parent_span_id = merged.parent_span_id.or(observed.parent_span_id);
        merged.observed_model = merged.observed_model.or(observed.observed_model);
        merged.agent_type = merged.agent_type.or(observed.agent_type);
        merged.stop_observed |= observed.stop_observed;
        // A transcript can expose a planned call before its completion hook.
        // Keep the later native duration instead of leaving that call unmeasured.
        if merged.elapsed_ms.is_none() && observed.elapsed_ms.is_some() {
            merged.elapsed_ms = observed.elapsed_ms;
            merged.started_at = observed.started_at;
            merged.ended_at = observed.ended_at;
        }
        if observed.measurement.is_some() {
            let max = |a: Option<u64>, b: Option<u64>| a.into_iter().chain(b).max();
            let cumulative_request = super::Tokens {
                input: max(merged.tokens.input, observed.tokens.input),
                output: max(merged.tokens.output, observed.tokens.output),
                cache_read_input: max(
                    merged.tokens.cache_read_input,
                    observed.tokens.cache_read_input,
                ),
                cache_write_input: max(
                    merged.tokens.cache_write_input,
                    observed.tokens.cache_write_input,
                ),
                reasoning_output: max(
                    merged.tokens.reasoning_output,
                    observed.tokens.reasoning_output,
                ),
            };
            // Billing estimates may be corrected downward. Only repeated blocks
            // of one Claude response use the non-additive request merge.
            merged.tokens = if observed.measurement.as_ref().is_some_and(|measurement| {
                measurement.source == super::MeasurementSource::CodexEstimatedThreadUsage
            }) {
                observed.tokens
            } else {
                cumulative_request
            };
            merged.measurement = observed.measurement;
            merged.token_coverage = observed.token_coverage;
        }
        if merged.outcome == Outcome::Incomplete && observed.outcome != Outcome::Incomplete {
            merged.outcome = observed.outcome;
            merged.ended_at = observed.ended_at;
        }
        if merged != existing {
            store.write(&merged)?;
        }
        return Ok(());
    }
    store.write(&observed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::features::tracing::storage::{Capture, Launch};
    use serde_json::json;

    const EXECUTION: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

    #[test]
    fn estimated_model_slices_replace_the_previous_snapshot() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("state");
        crate::workspaces::storage::directory(&root).unwrap();
        let store = Store::open(&root, true).unwrap().unwrap();
        let owner = Span::session(
            "a".repeat(32),
            "b".repeat(32),
            &"c".repeat(32),
            "codex",
            Source::Native,
        );
        store.write(&owner).unwrap();
        let mut measured = child(
            &owner,
            "d".repeat(32),
            Some(owner.id.clone()),
            Kind::Measurement,
        );
        measured.measurement = Some(super::super::Measurement {
            source: super::super::MeasurementSource::CodexEstimatedThreadUsage,
            granularity: super::super::Granularity::Session,
            estimated: true,
            producer: None,
        });
        measured.tokens.input = Some(10);
        store_event(&store, measured.clone()).unwrap();
        measured.tokens.input = Some(8);
        store_event(&store, measured.clone()).unwrap();
        assert_eq!(
            store.read(&measured.id).unwrap().unwrap().tokens.input,
            Some(8)
        );
    }

    #[test]
    fn native_hub_result_links_an_editor_coordinator_to_existing_cross_workspace_work() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("state");
        crate::workspaces::storage::directory(&root).unwrap();
        let store = Store::open(&root, true).unwrap().unwrap();
        let owner = Span::session(
            "a".repeat(32),
            "b".repeat(32),
            &"c".repeat(32),
            "codex",
            Source::Native,
        );
        let child_session = Span::session(
            "d".repeat(32),
            owner.project_id.clone(),
            &"e".repeat(32),
            "claude",
            Source::HubTerminal,
        );
        let nested = child_session.child("f".repeat(32), Kind::Turn);
        for span in [&owner, &child_session, &nested] {
            store.write(span).unwrap();
        }
        let tool = observation_id(&owner.id, "session", "tool", "call");
        let result = json!({"structuredContent":{"version":2,"ok":true,"data":{"execution":child_session.id,"workspace_id":child_session.workspace_id}}});
        link_hub_result(&store, &owner, &tool, &json!({"text":result.to_string()})).unwrap();
        assert_eq!(
            store.read(&child_session.id).unwrap().unwrap().trace_id,
            child_session.id
        );
        link_hub_result(&store, &owner, &tool, &result).unwrap();
        link_hub_result(&store, &owner, &tool, &result).unwrap();
        let linked = store.read(&child_session.id).unwrap().unwrap();
        assert_eq!(linked.trace_id, owner.trace_id);
        assert_eq!(linked.parent_span_id.as_deref(), Some(tool.as_str()));
        assert_eq!(linked.workspace_id, child_session.workspace_id);
        assert_eq!(
            store.read(&nested.id).unwrap().unwrap().trace_id,
            owner.trace_id
        );
        assert_eq!(
            store.resolve_trace(&child_session.id).unwrap(),
            owner.trace_id
        );
        assert_eq!(store.candidates(None, 10).unwrap().len(), 3);
    }

    fn capture(root: &Path, host: Host) -> Capture {
        crate::workspaces::storage::directory(root).expect("initialize private state");
        let store = Store::open(root, true)
            .expect("create trace directory")
            .expect("store");
        Capture::admit(
            root,
            &store,
            "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".into(),
            &crate::features::tracing::Tags::default(),
            Launch {
                workspace: "cccccccccccccccccccccccccccccccc",
                execution: EXECUTION,
                agent: host.name(),
                requested_model: None,
                tags: crate::features::tracing::Tags::default(),
                parent: None,
                relay: false,
                resumed_session: None,
            },
        )
        .expect("begin terminal")
    }

    #[test]
    fn native_events_keep_names_and_edges_and_drop_payloads_on_replay() {
        let temp = tempfile::tempdir().expect("temporary folder");
        let root = temp.path().join("state");
        let capture = capture(&root, Host::Claude);

        let observe = |name, fields: Value| {
            let mut event = json!({"hook_event_name":name, "session_id":"native-session", "prompt_id":"native-prompt"});
            event
                .as_object_mut()
                .expect("event object")
                .extend(fields.as_object().expect("field object").clone());
            let event = serde_json::from_value(event).expect("native event");
            record(&root, EXECUTION, &event, Host::Claude).expect("save event");
        };
        observe("SessionStart", json!({"model":"claude-observed"}));
        observe(
            "PostToolUse",
            json!({"tool_use_id":"skill-1", "tool_name":"Skill", "model":"skill-model", "tool_input":{"skill":"review", "args":"private args"}}),
        );
        let mcp_call = json!({"agent_id":"agent-a", "tool_use_id":"mcp-1", "tool_name":"mcp__acme__search", "tool_input":{"skill":{"id":"private MCP argument"}}, "tool_response":"private result"});
        observe("PostToolUse", mcp_call.clone());
        observe("UserPromptSubmit", json!({"prompt":"private prompt"}));
        observe(
            "SubagentStart",
            json!({"agent_id":"agent-a", "agent_type":"Explore"}),
        );
        let stop = json!({"agent_id":"agent-a"});
        observe("SubagentStop", stop.clone());
        observe(
            "SubagentStart",
            json!({"agent_id":"agent-a", "model":"subagent-model"}),
        );
        observe("PostToolUse", mcp_call);
        observe("SubagentStop", stop.clone());
        observe("SubagentStop", stop);
        observe("Stop", json!({"last_assistant_message":"private answer"}));
        capture.settle(Outcome::Completed).expect("settle terminal");

        let store = Store::open(&root, false)
            .expect("open store")
            .expect("trace store");
        let spans: Vec<_> = store
            .candidates(None, 10)
            .expect("find spans")
            .iter()
            .map(|id| store.read(id).expect("read span").expect("span"))
            .collect();
        assert_eq!(spans.len(), 5);
        let span = |kind| {
            spans
                .iter()
                .find(|span| span.kind == kind)
                .expect("observed kind")
        };
        assert_eq!(
            span(Kind::Session).observed_model.as_deref(),
            Some("claude-observed")
        );
        assert_eq!(span(Kind::Skill).skill.as_deref(), Some("review"));
        assert_eq!(
            span(Kind::Skill).observed_model.as_deref(),
            Some("skill-model")
        );
        assert_eq!(span(Kind::McpTool).server.as_deref(), Some("acme"));
        assert_eq!(
            span(Kind::McpTool).parent_span_id.as_deref(),
            Some(span(Kind::Subagent).id.as_str())
        );
        assert_eq!(
            span(Kind::Skill).parent_span_id.as_deref(),
            Some(span(Kind::Turn).id.as_str())
        );
        assert_eq!(span(Kind::Subagent).agent_type.as_deref(), Some("Explore"));
        assert_eq!(
            span(Kind::Subagent).observed_model.as_deref(),
            Some("subagent-model")
        );
        for kind in [Kind::Subagent, Kind::Turn] {
            assert!(span(kind).stop_observed);
            assert_eq!(span(kind).outcome, Outcome::Incomplete);
            assert!(span(kind).ended_at.is_none());
        }
        assert!(spans.iter().all(|span| span.trace_id == EXECUTION));
        let text = serde_json::to_string(&spans).expect("render spans");
        for payload in [
            "private prompt",
            "private args",
            "private MCP argument",
            "private result",
            "private answer",
            "native-session",
            "native-prompt",
        ] {
            assert!(!text.contains(payload));
        }
    }

    #[test]
    fn codex_activity_uses_native_turn_identity_and_records_interruptions() {
        let temp = tempfile::tempdir().expect("temporary folder");
        let root = temp.path().join("state");
        let _capture = capture(&root, Host::Codex);
        for event in [
            json!({"hook_event_name":"UserPromptSubmit", "session_id":"native-session", "turn_id":"native-turn", "model":"codex-observed"}),
            json!({"hook_event_name":"PostToolUse", "session_id":"native-session", "turn_id":"native-turn", "tool_use_id":"mcp-1", "tool_name":"mcp__acme__search", "model":"codex-tool-model", "tool_input":{"skill":{"id":"private MCP argument"}}, "tool_response":{"isError":true,"content":[{"type":"text","text":"private MCP result"}]}}),
            json!({"hook_event_name":"Stop", "session_id":"native-session", "turn_id":"native-turn"}),
            json!({"hook_event_name":"Interrupt", "session_id":"native-session", "turn_id":"native-turn"}),
        ] {
            let event = serde_json::from_value(event).expect("native event");
            record(&root, EXECUTION, &event, Host::Codex).expect("save event");
        }
        let store = Store::open(&root, false)
            .expect("open store")
            .expect("trace store");
        let turn_id = observation_id(EXECUTION, "native-session", "turn", "native-turn");
        let turn = store
            .read(&turn_id)
            .expect("read turn")
            .expect("native turn");
        assert_eq!(turn.outcome, Outcome::Interrupted);
        assert!(turn.stop_observed);
        assert_eq!(turn.observed_model.as_deref(), Some("codex-observed"));
        let tool_id = observation_id(EXECUTION, "native-session", "tool", "mcp-1");
        let tool = store
            .read(&tool_id)
            .expect("read tool")
            .expect("native tool");
        assert_eq!(tool.parent_span_id.as_deref(), Some(turn_id.as_str()));
        assert_eq!(tool.tool.as_deref(), Some("search"));
        assert_eq!(tool.server.as_deref(), Some("acme"));
        assert_eq!(tool.observed_model.as_deref(), Some("codex-tool-model"));
        assert_eq!(tool.outcome, Outcome::Failed);
        let exported = serde_json::to_string(&tool).expect("render tool span");
        assert!(!exported.contains("private MCP"));
    }

    /// The hook-host index entry for `hint`, as the hook stores it.
    #[cfg(target_os = "macos")]
    fn hook_host_path(root: &Path, hint: &str) -> std::path::PathBuf {
        let key = derived_id(&format!("hook-host\0{hint}"));
        root.join("agent-traces")
            .join(format!("hook-host-{key}.json"))
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn an_unreadable_hook_host_entry_is_a_cache_miss_not_a_lost_hook() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("state");
        crate::workspaces::storage::directory(&root).unwrap();
        drop(Store::open(&root, true).unwrap());
        let entry = hook_host_path(&root, EXECUTION);
        std::fs::write(&entry, b"{\"version\":9,\"value\":{}}").unwrap();
        std::fs::set_permissions(&entry, std::os::unix::fs::PermissionsExt::from_mode(0o600))
            .unwrap();
        let caller = workspaces::closure::caller::Caller::current();
        let mut state = Some(workspaces::model::Registry::default());
        assert_eq!(
            hosting_agent(&root, &caller, Some(EXECUTION), &mut state).unwrap(),
            None
        );
        // A newer entry is preserved for the Hub that wrote it.
        assert_eq!(
            std::fs::read(hook_host_path(&root, EXECUTION)).unwrap(),
            b"{\"version\":9,\"value\":{}}"
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_named_execution_that_cannot_run_again_is_remembered_as_no_agent() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("state");
        crate::workspaces::storage::directory(&root).unwrap();
        let caller = workspaces::closure::caller::Caller::current();
        // The registry no longer holds the execution the environment names.
        let mut state = Some(workspaces::model::Registry::default());
        assert_eq!(
            hosting_agent(&root, &caller, Some(EXECUTION), &mut state).unwrap(),
            None
        );
        let store = Store::open(&root, false).unwrap().unwrap();
        let key = derived_id(&format!("hook-host\0{EXECUTION}"));
        let known: HookHost = store.index("hook-host", &key).unwrap().unwrap();
        assert_eq!(known.owner, EXECUTION);
        assert!(known.anchor.is_none());
        drop(store);
        // The next hook answers from the trace store, without a registry.
        let mut unread = None;
        assert_eq!(
            hosting_agent(&root, &caller, Some(EXECUTION), &mut unread).unwrap(),
            None
        );
        assert!(unread.is_none());
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn native_codex_usage_and_explicit_spawn_receivers_survive_settlement_and_replay() {
        let temp = tempfile::tempdir().expect("temporary folder");
        let root = temp.path().join("state");
        let capture = capture(&root, Host::Codex);
        let event: Event = serde_json::from_value(json!({"session_id":"native-session", "turn_id":"native-turn", "hook_event_name":"UserPromptSubmit"})).unwrap();
        record(&root, EXECUTION, &event, Host::Codex).unwrap();
        let snapshot = || super::super::codex::Snapshot {
            cwd: temp.path().into(),
            tokens: super::super::Tokens {
                input: Some(20),
                output: Some(5),
                cache_read_input: Some(10),
                ..Default::default()
            },
            model: Some("codex-model".into()),
            by_model: std::collections::BTreeMap::new(),
            producer: Some("codex-fixture/0.177.3".into()),
            items: vec![
                json!({"turnId":"native-turn","item":{"type":"collabAgentToolCall","tool":"spawnAgent","id":"launch-1","senderThreadId":"native-session","receiverThreadIds":["child-1"],"status":"completed","prompt":"private prompt"}}),
            ],
        };
        for _ in 0..2 {
            codex_evidence(
                &root,
                EXECUTION,
                "cccccccccccccccccccccccccccccccc",
                &event,
                snapshot(),
            )
            .unwrap();
        }
        capture.settle(Outcome::Interrupted).unwrap();
        let store = Store::open(&root, false).unwrap().unwrap();
        let session = store.read(EXECUTION).unwrap().unwrap();
        assert_eq!(session.tokens.input, Some(20));
        assert_eq!(session.token_coverage, Coverage::Partial);
        assert_eq!(session.observed_model.as_deref(), Some("codex-model"));
        let launch = observation_id(EXECUTION, "native-session", "tool", "launch-1");
        let child = store
            .read(&observation_id(
                EXECUTION,
                "native-session",
                "subagent",
                "child-1",
            ))
            .unwrap()
            .unwrap();
        assert_eq!(child.parent_span_id.as_deref(), Some(launch.as_str()));
        assert_eq!(store.candidates(None, 10).unwrap().len(), 4);
        assert!(
            !serde_json::to_string(&child)
                .unwrap()
                .contains("private prompt")
        );
    }
}
