//! Read-only agent inspection; it starts no manager or model turn.

use super::{
    capabilities,
    model::{Agent, Capabilities, Input, Observation, Operation, Phase, State, Verification},
    protocol::{Backend, Reply, Request},
    state,
};
use crate::execution::graph::Execution;
use crate::execution::process::model::Plan;
use crate::features::pagination;
use crate::features::task;
use crate::features::task::model::Document;
use crate::workspaces::model::{HistoryKind, Registry, Tag, Workspace};
use crate::workspaces::storage::{Store, history};
use crate::workspaces::{Error, Result};
use canonic_mcp_kit::page::{Builder, Limits, Position, Request as PageRequest};
use serde_json::{Value, json};
use std::ops::Bound;
use std::path::Path;
use std::sync::Arc;

/// Host observations one `agent list --refresh` makes.
const REFRESHES: usize = 2;

pub(crate) fn connect(kind: &str, host: &str) -> Result<Box<dyn Backend>> {
    #[cfg(unix)]
    {
        super::adapter(kind)?.connect(host)
    }
    #[cfg(not(unix))]
    {
        let _ = (kind, host);
        Err(Error::new(
            "agent_unavailable",
            "local host connections require Unix",
        ))
    }
}

/// The compact task summary an agent receives as frozen context.
pub(crate) fn context(doc: &Document) -> Result<String> {
    Ok(serde_json::to_string(&task::read(
        doc,
        "task_show",
        &task::model::Input {
            section: "summary".into(),
            ..task::model::Input::default()
        },
    )?)?)
}

/// Whether `capabilities` can serve this start: a no-turn start, followed by
/// a turn when a prompt is supplied.
pub(crate) fn can_start(capabilities: &Capabilities, prompt: bool) -> bool {
    let available = |name| capabilities::is_available(capabilities, name);
    available("start") && (!prompt || available("turn_start") && available("inspect"))
}

/// The successful `requires_terminal` result: a launch command for the user,
/// with the prompt and context kept out of it. Nothing is recorded.
pub(crate) fn requires_terminal(
    root: &Path,
    workspace: &Workspace,
    address: &str,
    input: &Input,
    context: &str,
    capabilities: &Capabilities,
    reason: &str,
) -> Result<Value> {
    let kind = input.kind.as_deref().unwrap_or_default();
    let command = capabilities::terminal_command(
        kind,
        address,
        root,
        &workspace.checkout.path,
        None,
        input.model.as_deref(),
    )?;
    Ok(json!({
        "outcome": "requires_terminal",
        "kind": kind,
        "workspace_id": workspace.id,
        "address": address,
        "terminal_command": command,
        "prompt": input.prompt,
        "context": context,
        "reason": reason,
        "capabilities": capabilities,
    }))
}

/// `agent start` for a kind no host can start: returned without a manager.
pub(crate) fn start_fallback(root: &Path, input: &Input) -> Result<Option<Value>> {
    let kind = input
        .kind
        .as_deref()
        .ok_or_else(|| Error::new("invocation", "name the agent kind to start"))?;
    let adapter = super::adapter(kind)?;
    capabilities::validate(input.model.as_deref(), input.prompt.as_deref())?;
    super::shield::validate_mode(input.shield_mode.as_deref())?;
    let best = adapter.capabilities(true);
    let reason = if !can_start(&best, input.prompt.is_some()) {
        "Hub cannot start this kind of agent itself; run the terminal command and give it the prompt."
    } else if input.host.is_none() {
        "No running host was selected with --host; run the terminal command, or name the host."
    } else {
        return Ok(None);
    };
    let state = Store::snapshot(root)?;
    let workspace = task::storage::selected(&state, &input.workspace)?;
    super::prepare_publication(root, workspace, kind);
    let doc = task::storage::load(root, &state, workspace)?;
    let value = requires_terminal(
        root,
        workspace,
        &state.address(workspace),
        input,
        &context(&doc)?,
        &adapter.capabilities(false),
        reason,
    )?;
    Ok(Some(value))
}

/// One agent as list and show report it, with its capabilities and the
/// terminal command that continues it.
fn view(
    root: &Path,
    address: &str,
    doc: &Document,
    agent: &Agent,
    observation: Option<&Observation>,
    sequence: u64,
    connected: Option<&Capabilities>,
) -> Result<Value> {
    let mut value = state::record_view(agent, observation, sequence);
    value["source"] = json!("host_thread");
    value["capabilities"] = match connected {
        Some(capabilities) => json!(capabilities),
        None => json!(capabilities::capabilities(&agent.kind, false)?),
    };
    value["terminal_command"] = json!(
        capabilities::terminal_command(
            &agent.kind,
            address,
            root,
            &agent.checkout.path,
            Some(agent),
            None
        )
        .ok()
    );
    if let Some(operation) = state::blocked(doc, &agent.id) {
        value["operation"] = json!(operation);
    }
    Ok(value)
}

/// One `agent list` entry: a host-thread agent record, or a live agent
/// terminal execution of the workspace.
#[derive(Clone, Copy)]
enum Entry<'a> {
    Record(&'a Agent),
    Terminal(&'a Execution),
}

/// Records come first, in agent ID order, then terminals in execution ID
/// order under this keyset prefix. IDs are lowercase hex, which sorts below
/// it, so a terminal position lies after every record position.
const TERMINAL_KEY: char = 't';

impl Entry<'_> {
    fn position(self) -> Position {
        Position::Keyset(match self {
            Self::Record(agent) => agent.id.clone().into_bytes(),
            Self::Terminal(execution) => format!("{TERMINAL_KEY}{}", execution.id).into_bytes(),
        })
    }
}

/// The position a list page resumes after: an agent ID, or a terminal's
/// prefixed execution ID.
fn resume_key(key: Option<Vec<u8>>) -> Result<Option<String>> {
    key.map(|key| {
        String::from_utf8(key)
            .ok()
            .filter(|key| {
                crate::workspaces::model::valid_id(key.strip_prefix(TERMINAL_KEY).unwrap_or(key))
            })
            .ok_or_else(|| canonic_mcp_kit::page::Error::InvalidCursor.into())
    })
    .transpose()
}

/// The workspace's agent records after `resume`; none after a terminal's
/// position, which sorts after every agent ID.
fn records<'a>(document: &'a Document, resume: Option<&str>) -> impl Iterator<Item = &'a Agent> {
    document
        .agents
        .range::<str, _>((
            resume.map_or(Bound::Unbounded, Bound::Excluded),
            Bound::Unbounded,
        ))
        .map(|(_, agent)| agent)
}

/// The workspace's live agent terminals after `resume`: executions that
/// recorded an agent kind and have not finished, read through the live index.
/// One awaiting recovery stays listed; its process may still run.
fn terminals<'a>(
    state: &'a Registry,
    workspace: &str,
    resume: Option<&str>,
) -> impl Iterator<Item = &'a Execution> {
    let start = resume
        .and_then(|key| key.strip_prefix(TERMINAL_KEY))
        .map_or(Bound::Unbounded, Bound::Excluded);
    state
        .executions
        .executions
        .find_from(Tag::LiveWorkspace, workspace, start)
        .map(|(_, execution)| execution)
        .filter(|execution| is_live_terminal(execution))
}

fn is_live_terminal(execution: &Execution) -> bool {
    execution.agent_kind.is_some() && !execution.phase.finished()
}

/// A live agent terminal by exact execution ID in this project's registry.
pub(crate) fn live_terminal<'a>(state: &'a Registry, id: &str) -> Option<&'a Execution> {
    state
        .executions
        .executions
        .get(id)
        .filter(|execution| is_live_terminal(execution))
}

/// Whether `execution` is a foreground `agent_run` turn admitted over protocol
/// pipes rather than an interactive PTY terminal.
pub(crate) fn is_relayed_execution(state: &Registry, execution: &Execution) -> bool {
    command_plan(state, execution).is_some_and(|plan| {
        plan.services
            .get("command")
            .and_then(|service| service.terminal.as_ref())
            .is_some_and(|terminal| terminal.size.pipe)
    })
}

/// The launch plan of `execution`'s command, live or ended.
pub(crate) fn command_plan(state: &Registry, execution: &Execution) -> Option<Arc<Plan>> {
    let node = execution.roots.get("command")?;
    if let Some(plan) = state.node_plans.get(node) {
        return Some(Arc::clone(plan));
    }
    #[cfg(unix)]
    {
        let run = state.runs.get(node)?;
        // An ended run's temporary folder may already be gone.
        crate::execution::process::plan::load_retained(&run.plan_path, &run.plan_digest)
            .ok()
            .map(Arc::new)
    }
    #[cfg(not(unix))]
    {
        None
    }
}

/// Whether the project state at `root` records execution `id` as a relayed
/// `agent_run` turn; unreadable state or an unknown execution is not.
#[cfg(target_os = "macos")]
pub(crate) fn is_relayed_execution_at(root: &Path, id: &str) -> bool {
    crate::workspaces::storage::Store::snapshot(root).is_ok_and(|registry| {
        registry
            .executions
            .executions
            .get(id)
            .is_some_and(|execution| is_relayed_execution(&registry, execution))
    })
}

/// The live `agent_run` turns in project state `root`, whichever session
/// started them.
#[cfg(target_os = "macos")]
pub(crate) fn relayed_turns(root: &Path) -> Vec<Value> {
    let Ok(state) = Store::snapshot(root) else {
        return Vec::new();
    };
    state
        .executions
        .executions
        .live()
        .map(|(_, execution)| execution)
        .filter(|execution| is_live_terminal(execution) && is_relayed_execution(&state, execution))
        .take(16)
        .map(|execution| {
            let address = state
                .workspaces
                .get(&execution.workspace_id)
                .map(|workspace| state.address(workspace));
            json!({
                "kind": execution.agent_kind,
                "workspace": address,
                "workspace_id": execution.workspace_id,
                "execution": execution.id,
            })
        })
        .collect()
}

/// A live agent terminal as `agent list` and `agent show` report it.
pub(in crate::features::agents) fn terminal_view(
    root: &Path,
    state: &Registry,
    execution: &Execution,
) -> Value {
    let relayed = is_relayed_execution(state, execution);
    let turn_observable = !relayed
        && execution
            .agent_kind
            .as_deref()
            .is_some_and(super::terminal_turn_observable);
    let mut view = json!({
        "source": "terminal",
        "kind": execution.agent_kind,
        "workspace_id": execution.workspace_id,
        "execution": execution.id,
        "state": execution.phase,
        "turn_observable": turn_observable,
    });
    if relayed {
        view["observation_hint"] = json!(super::RELAY_OBSERVATION_HINT);
    } else {
        view["attach_command"] = json!(super::attach_command(root, &execution.id));
        if !turn_observable {
            view["observation_hint"] = json!(super::TERMINAL_OBSERVATION_HINT);
        }
    }
    #[cfg(target_os = "macos")]
    if !relayed || execution.agent_kind.as_deref() == Some("claude") {
        crate::workspaces::client::agent_terminal::report_owner_state(
            root,
            &execution.id,
            &mut view,
        );
    }
    view
}

/// `agent list` and `agent show`, from committed state. `--refresh` asks at
/// most two hosts and saves what they report in the observation cache.
pub(crate) fn inspect(root: &Path, name: &str, input: &Input) -> Result<Value> {
    inspect_registry(root, &Store::snapshot(root)?, name, input)
}

fn selected_entry<'a>(
    state: &'a Registry,
    document: &'a Document,
    workspace: &Workspace,
    id: Option<&str>,
) -> Result<Entry<'a>> {
    let error = match state::selected(document, id) {
        Ok(agent) => return Ok(Entry::Record(agent)),
        Err(error) => error,
    };
    let execution = id
        .and_then(|id| state.executions.executions.get(id))
        .filter(|e| e.workspace_id == workspace.id && e.agent_kind.is_some())
        .ok_or(error)?;
    Ok(Entry::Terminal(execution))
}

/// The workspace of the execution `id` names, live or in history. An exact
/// execution ID selects its workspace wherever the caller runs.
pub(crate) fn execution_workspace<'a>(state: &'a Registry, id: &str) -> Option<&'a str> {
    if let Some(execution) = state.executions.executions.get(id) {
        return Some(&execution.workspace_id);
    }
    state
        .history
        .get(id)
        .filter(|entry| entry.kind == HistoryKind::Execution)
        .map(|entry| entry.workspace_id.as_str())
}

/// Whether `id` names an ended agent terminal, or an execution that has
/// already left the registry for history.
#[cfg(target_os = "macos")]
pub(crate) fn is_ended(state: &Registry, id: &str) -> bool {
    match state.executions.executions.get(id) {
        Some(execution) => execution.agent_kind.is_some() && execution.phase.finished(),
        None => execution_workspace(state, id).is_some(),
    }
}

/// How an ended agent ended, as `agent show`, `agent_terminal_read` and a
/// stopped `agent_run` turn report it.
pub(crate) fn end_reason(reason: Option<&str>) -> Option<&'static str> {
    Some(match reason? {
        "client_disconnected" => "The session or process that started this agent ended.",
        "user_stop" => "It was stopped through Hub.",
        "interrupt" => "It was interrupted.",
        "output_closed" => "The reader of its output closed.",
        "completed" => "Its turn finished.",
        "terminal_unopened" => "Hub could not connect to it after starting it.",
        "relay_failed" => "Hub could not continue its turn.",
        "workspace_closing" => "Its workspace was closing.",
        _ => return None,
    })
}

/// An ended agent terminal as `agent show` reports it.
fn ended_view(root: &Path, state: &Registry, execution: &Execution) -> Value {
    let mut view = json!({
        "source": "terminal",
        "kind": execution.agent_kind,
        "workspace_id": execution.workspace_id,
        "execution": execution.id,
        "state": execution.phase,
        "ended": true,
        "reason": execution.reason,
        "messages_lookup": {"tool":"task_show","arguments":{
            "workspace":execution.workspace_id,"section":"messages",
        }},
        "terminal_lookup": {"tool":"agent_terminal_read","execution":execution.id},
    });
    if let Some(detail) = end_reason(execution.reason.as_deref()) {
        view["reason_detail"] = json!(detail);
    }
    if let Some(code) = execution
        .roots
        .get("command")
        .and_then(|id| state.executions.instances.get(id))
        .and_then(|instance| instance.exit_code)
    {
        view["exit_code"] = json!(code);
    }
    #[cfg(target_os = "macos")]
    add_resume(root, state, execution, &mut view);
    #[cfg(not(target_os = "macos"))]
    let _ = root;
    view
}

/// Adds to an ended terminal's `view` how to continue its conversation, if it
/// recorded one.
#[cfg(target_os = "macos")]
fn add_resume(root: &Path, state: &Registry, execution: &Execution, view: &mut Value) {
    use crate::workspaces::{client::agent_terminal::conversation, project};
    let Some(kind) = &execution.agent_kind else {
        return;
    };
    if conversation::recorded(state, execution).is_none() {
        return;
    }
    let (id, workspace) = (&execution.id, &execution.workspace_id);
    view["resume_command"] = json!(project::command(
        root,
        &format!("agent start {kind} -w {workspace} --resume {id}")
    ));
    view["resume_tool"] = json!({"tool":"agent_start","arguments":{
        "workspace":workspace,"kind":kind,"resume":id,
    }});
}

/// `inspect` over `state`, which tests can hold executions in that only a
/// full admission could commit.
pub(in crate::features::agents) fn inspect_registry(
    root: &Path,
    state: &Registry,
    name: &str,
    input: &Input,
) -> Result<Value> {
    let workspace = task::storage::selected(state, &input.workspace)?;
    let address = state.address(workspace);
    let document = task::storage::load(root, state, workspace)?;
    let reference = state.planning.get(&workspace.id);
    let scope = pagination::scope("agent_list", &(&workspace.id, &input.refresh))?;
    let resume = resume_key(pagination::start(&scope, &input.page)?)?;
    let request = PageRequest::from_cli(
        input.page.cursor.as_deref(),
        input.page.limit,
        Limits::STANDARD,
    )?;
    let limit = usize::try_from(request.limit.get()).expect("validated item limit");
    // A finished execution soon leaves the registry for its workspace's history.
    let archived = match input.id.as_deref() {
        Some(id) if name == "agent_show" && !state.executions.executions.contains_key(id) => {
            history::with_history_of(state, root, id)?
        }
        _ => None,
    };
    let recorded = archived.as_ref().unwrap_or(state);
    let mut entries: Vec<_> = if name == "agent_show" {
        vec![selected_entry(
            recorded,
            &document,
            workspace,
            input.id.as_deref(),
        )?]
    } else {
        records(&document, resume.as_deref())
            .map(Entry::Record)
            .chain(terminals(state, &workspace.id, resume.as_deref()).map(Entry::Terminal))
            .take(limit + 1)
            .collect()
    };
    let mut more = name == "agent_list" && entries.len() > limit;
    if more {
        entries.pop();
    }
    let records: Vec<_> = entries
        .iter()
        .filter_map(|entry| match entry {
            Entry::Record(agent) => Some(*agent),
            Entry::Terminal(_) => None,
        })
        .collect();
    let Refreshed {
        cache,
        outcomes: refreshes,
        omitted,
        cache_error,
    } = refresh_page(&records, input.refresh, state, &document, reference)?;
    let mut outcomes = refreshes.iter();
    let mut views = Vec::new();
    let mut builder = Builder::new(
        &scope,
        request.limit,
        Limits::STANDARD,
        1024 * 1024,
        "agent_show",
    )?;
    for entry in entries {
        let value = match entry {
            Entry::Record(agent) => {
                let outcome = outcomes.next().expect("one outcome per record");
                let connected = outcome.as_ref().and_then(|r| r.as_ref().ok());
                let mut value = view(
                    root,
                    &address,
                    &document,
                    agent,
                    cache.records.get(&agent.id),
                    cache.sequence,
                    connected,
                )?;
                if let Some(Err(error)) = outcome {
                    value["refresh_error"] = json!({"code":error.code,"message":error.message});
                }
                value
            }
            Entry::Terminal(execution) if execution.phase.finished() => {
                ended_view(root, recorded, execution)
            }
            Entry::Terminal(execution) => terminal_view(root, state, execution),
        };
        if name == "agent_show" {
            views.push(value);
        } else if !builder.push(value, &entry.position())? {
            more = true;
            break;
        }
    }
    let mut result = json!({"workspace_id":workspace.id,"address":address,"observation_sequence":cache.sequence,
        "cache_evictions":cache.evictions,"refreshed":refreshes.iter().flatten().count(),"omitted_refreshes":omitted,"cache_error":cache_error});
    if name == "agent_show" {
        result["agent"] = views.pop().expect("one selected agent");
    } else {
        let page = builder.finish(more);
        result["agents"] = json!(page.items);
        result["next_cursor"] = json!(page.next_cursor);
    }
    Ok(result)
}

struct Refreshed {
    cache: super::model::Observations,
    outcomes: Vec<Option<Result<Capabilities>>>,
    omitted: usize,
    cache_error: Option<String>,
}

fn refresh_page(
    records: &[&Agent],
    enabled: bool,
    state: &Registry,
    document: &Document,
    reference: Option<&task::storage::Reference>,
) -> Result<Refreshed> {
    let mut cache = super::observation::load(reference)?;
    // Never remove observations a concurrent writer added to the shared cache.
    super::observation::retain(&mut cache, document);
    let mut fresh = Vec::new();
    let mut refreshes = Vec::new();
    let mut omitted = 0;
    for agent in records {
        let refreshable =
            agent.state == State::Active && agent.host.is_some() && !agent.thread_id.is_empty();
        if !enabled || !refreshable {
            refreshes.push(None);
        } else if refreshes.iter().flatten().count() >= REFRESHES {
            omitted += 1;
            refreshes.push(None);
        } else {
            match refresh(agent, state) {
                Ok((observation, capabilities)) => {
                    fresh.push(observation);
                    refreshes.push(Some(Ok(capabilities)));
                }
                Err(error) => refreshes.push(Some(Err(error))),
            }
        }
    }
    for observation in &fresh {
        super::observation::update(&mut cache, observation.clone())?;
    }
    let cache_error = match (fresh.is_empty(), reference) {
        (false, Some(reference)) => match super::observation::transaction(reference, |current| {
            for observation in fresh {
                super::observation::update(current, observation)?;
            }
            Ok((current.sequence, current.evictions))
        }) {
            Ok((sequence, evictions)) => {
                cache.sequence = sequence;
                cache.evictions = evictions;
                None
            }
            Err(error) => Some(error.code),
        },
        _ => None,
    };
    Ok(Refreshed {
        cache,
        outcomes: refreshes,
        omitted,
        cache_error,
    })
}

/// A fresh observation of `agent`'s thread, with what the host connection
/// permits. A thread bound elsewhere or rooted in another checkout is reported
/// as a mismatch, never rebound.
pub(crate) fn refresh(agent: &Agent, registry: &Registry) -> Result<(Observation, Capabilities)> {
    let (mut observation, capabilities) = probe(agent)?;
    check_binding(agent, &mut observation, registry)?;
    Ok((observation, capabilities))
}

/// Asks the agent's host what it observes, without reading project state, so
/// callers can probe without holding the registry.
pub(crate) fn probe(agent: &Agent) -> Result<(Observation, Capabilities)> {
    let host = agent.host.as_ref().ok_or_else(|| {
        Error::new(
            "agent_unavailable",
            "this agent was started without a host connection",
        )
    })?;
    let mut backend = connect(&agent.kind, host)?;
    capabilities::available(&backend.info().capabilities, "inspect")?;
    let Reply::Observation(mut observation) = backend.request(Request::Inspect {
        thread_id: agent.thread_id.clone(),
    })?
    else {
        return Err(Error::new(
            "agent_unavailable",
            "host inspection omitted its observation",
        ));
    };
    observation.agent_id.clone_from(&agent.id);
    let _ = state::verify(&mut observation, &agent.checkout, &agent.thread_id);
    if agent.verification == Verification::Verified && observation.host_id != agent.host_id {
        observation.verification = Verification::Mismatch;
    }
    Ok((observation, backend.info().capabilities.clone()))
}

/// Marks `observation` mismatched when another agent record holds its host
/// thread's binding.
pub(crate) fn check_binding(
    agent: &Agent,
    observation: &mut Observation,
    registry: &Registry,
) -> Result<()> {
    let key = state::key(&agent.kind, &observation.host_id, &observation.thread_id)?;
    if registry.planning.iter().any(|(workspace, reference)| {
        reference
            .bindings
            .get(&key)
            .is_some_and(|id| workspace != &agent.workspace_id || id != &agent.id)
    }) {
        observation.verification = Verification::Mismatch;
    }
    Ok(())
}

/// The workspace whose retained agent operations include `operation`.
pub(crate) fn locate<'a>(registry: &'a Registry, operation: &str) -> Option<&'a Workspace> {
    registry
        .planning
        .iter()
        .find(|(_, reference)| reference.agent_operations.contains(operation))
        .and_then(|(workspace, _)| registry.workspaces.get(workspace))
}

/// What `operation show` reports for an agent request: phase, receipts,
/// missing evidence and the next step.
pub(crate) fn operation_view(
    address: &str,
    workspace: &Workspace,
    doc: &Document,
    operation: &Operation,
    live: bool,
) -> Value {
    let agent = doc.agents.get(&operation.agent_id);
    let missing: Vec<&str> = match operation.phase {
        Phase::OutcomeUnknown => [
            operation.thread_id.is_none().then_some("thread_id"),
            (operation.pending_effect.as_deref() == Some("turn") && operation.turn_id.is_none())
                .then_some("turn_id"),
            (operation.pending_effect.as_deref() == Some("archive"))
                .then_some("archive_acknowledgement"),
        ]
        .into_iter()
        .flatten()
        .collect(),
        _ => Vec::new(),
    };
    let next = match operation.phase {
        Phase::OutcomeUnknown if operation.acknowledged_unknown.is_some() => {
            "The unknown outcome was acknowledged; host work it may have started is not undone. New work needs a new request."
        }
        Phase::OutcomeUnknown => {
            "Hub cannot establish what the host did. Check the agent in its host, then acknowledge with hub operation cancel ID --reason TEXT; nothing is resent."
        }
        phase if phase.active() => {
            "The request is in progress; hub operation cancel ID cancels its unsent phases."
        }
        _ => "The request is settled.",
    };
    json!({
        "operation": operation,
        "agent": agent,
        "workspace_id": workspace.id,
        "address": address,
        "missing_evidence": missing,
        "next": next,
        "live": live,
    })
}
