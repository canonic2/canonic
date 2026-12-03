//! Read-only agent inspection; it starts no manager or model turn.

use super::{
    capabilities,
    model::{Agent, Capabilities, Input, Observation, Operation, Phase, State, Verification},
    protocol::{Backend, Reply, Request},
    state,
};
use crate::features::pagination;
use crate::features::task;
use crate::features::task::model::Document;
use crate::workspaces::model::{Registry, Workspace};
use crate::workspaces::storage::Store;
use crate::workspaces::{Error, Result};
use canonic_mcp_kit::page::{Builder, Limits, Position, Request as PageRequest};
use serde_json::{Value, json};
use std::path::Path;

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
    if input.shield_mode.is_some() && input.host.is_some() {
        return Err(super::shield::host_unsupported());
    }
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
    super::require_published(root, &workspace.checkout.path, kind)?;
    let doc = task::storage::load(root, &state, workspace)?;
    let mut value = requires_terminal(
        root,
        workspace,
        &state.address(workspace),
        input,
        &context(&doc)?,
        &adapter.capabilities(false),
        reason,
    )?;
    // The handoff supplies the token to Hub outside the workspace argv.
    if let Some(mode) = &input.shield_mode {
        let (_, token) = super::shield::launch_token(kind, mode, &workspace.checkout.path, true)?;
        let command = value["terminal_command"].as_str().unwrap_or_default();
        let reference = super::shield::stage_handoff(&token)?;
        value["terminal_command"] = json!(super::shield::with_token(command, &reference)?);
        value["shield_mode"] = json!(mode);
    }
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

/// `agent list` and `agent show`, from committed state. `--refresh` asks at
/// most two hosts and saves what they report in the observation cache.
pub(crate) fn inspect(root: &Path, name: &str, input: &Input) -> Result<Value> {
    let state = Store::snapshot(root)?;
    let workspace = task::storage::selected(&state, &input.workspace)?;
    let address = state.address(workspace);
    let document = task::storage::load(root, &state, workspace)?;
    let reference = state.planning.get(&workspace.id);
    let scope = pagination::scope("agent_list", &(&workspace.id, &input.refresh))?;
    let start = pagination::start(&scope, &input.page)?
        .map(String::from_utf8)
        .transpose()
        .map_err(|_| canonic_mcp_kit::page::Error::InvalidCursor)?;
    if start
        .as_deref()
        .is_some_and(|key| !crate::workspaces::model::valid_id(key))
    {
        return Err(canonic_mcp_kit::page::Error::InvalidCursor.into());
    }
    let request = PageRequest::from_cli(
        input.page.cursor.as_deref(),
        input.page.limit,
        Limits::STANDARD,
    )?;
    let mut records: Vec<_> = if name == "agent_show" {
        vec![state::selected(&document, input.id.as_deref())?]
    } else {
        document
            .agents
            .range::<String, _>((
                start
                    .as_ref()
                    .map_or(std::ops::Bound::Unbounded, std::ops::Bound::Excluded),
                std::ops::Bound::Unbounded,
            ))
            .map(|(_, agent)| agent)
            .take(usize::try_from(request.limit.get()).expect("validated item limit") + 1)
            .collect()
    };
    let mut more = name == "agent_list"
        && records.len() > usize::try_from(request.limit.get()).expect("validated item limit");
    if more {
        records.pop();
    }
    let Refreshed {
        cache,
        outcomes: refreshes,
        omitted,
        cache_error,
    } = refresh_page(&records, input.refresh, &state, &document, reference)?;
    let mut views = Vec::new();
    let mut builder = Builder::new(
        &scope,
        request.limit,
        Limits::STANDARD,
        1024 * 1024,
        "agent_show",
    )?;
    for (agent, refreshed) in records.iter().zip(&refreshes) {
        let connected = refreshed.as_ref().and_then(|r| r.as_ref().ok());
        let mut value = view(
            root,
            &address,
            &document,
            agent,
            cache.records.get(&agent.id),
            cache.sequence,
            connected,
        )?;
        if let Some(Err(error)) = refreshed {
            value["refresh_error"] = json!({"code":error.code,"message":error.message});
        }
        if name == "agent_show" {
            views.push(value);
        } else if !builder.push(value, &Position::Keyset(agent.id.as_bytes().to_vec()))? {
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
