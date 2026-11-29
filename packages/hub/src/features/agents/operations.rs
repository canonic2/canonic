//! Durable agent requests: admission, cancellation and bounded retention. Known
//! host effects are preserved and prompts are never replayed.

use super::{
    model::{Acknowledgement, Agent, HostInfo, Input, Operation, Phase, State, Verification},
    state,
};
use crate::features::task::model::Document;
use crate::workspaces::model::{Binding, Origin, id, now};
use crate::workspaces::{Error, Result};
use serde_json::json;

/// Settled operations each workspace keeps; unresolved ones are never evicted.
const SETTLED: usize = 32;
/// Expired request IDs each workspace remembers, so they cannot become new work.
const EXPIRED: usize = 256;

/// The normalized input a request ID was accepted with.
pub(crate) fn request_digest(name: &str, input: &Input) -> Result<String> {
    let mut input = input.clone();
    input.request_id = None;
    input.project = None;
    input.workspace.clear();
    crate::features::task::digest(&(name, input))
}

/// The retained operation a repeated request ID names, checked before
/// optimistic concurrency.
pub(crate) fn existing<'a>(
    doc: &'a Document,
    name: &str,
    input: &Input,
) -> Result<Option<&'a Operation>> {
    let Some(request) = &input.request_id else {
        return Ok(None);
    };
    if !crate::workspaces::model::valid_id(request) {
        return Err(Error::new(
            "request_id",
            "request_id must contain 32 lowercase hexadecimal digits",
        ));
    }
    if let Some(operation) = doc
        .agent_operations
        .values()
        .find(|op| &op.request_id == request)
    {
        if operation.digest != request_digest(name, input)? {
            return Err(Error::new(
                "request_id",
                "this request ID was accepted with different input",
            ));
        }
        return Ok(Some(operation));
    }
    if doc.agent_expired.contains(request) {
        return Err(Error::new(
            "agent_request_expired",
            "this request's retained receipt expired; inspect the agent and send new work with a new request ID",
        ));
    }
    Ok(None)
}

pub(crate) fn sequence_conflict(agent: &Agent) -> Error {
    let mut error = Error::new(
        "agent_conflict",
        "the agent's operation sequence changed; read it with hub agent show first",
    );
    error
        .context
        .insert("operation_sequence".into(), json!(agent.operation_sequence));
    error.context.insert("agent_id".into(), json!(agent.id));
    error
}

/// Checks the caller's expected sequence and advances it for new work.
pub(crate) fn advance(agent: &mut Agent, expected: Option<u64>) -> Result<()> {
    if expected.is_some_and(|expected| expected != agent.operation_sequence) {
        return Err(sequence_conflict(agent));
    }
    agent.operation_sequence = agent
        .operation_sequence
        .checked_add(1)
        .ok_or_else(|| Error::new("agent_capacity", "agent operation sequence exhausted"))?;
    agent.updated_at = now();
    Ok(())
}

/// The selected agent, ready for outward work on `host` in `checkout`.
pub(crate) fn ready<'a>(
    doc: &'a Document,
    input: &Input,
    checkout: &Binding,
    host_id: Option<&str>,
) -> Result<&'a Agent> {
    let agent = state::selected(doc, input.id.as_deref())?;
    if agent.state == State::Stopped {
        let mut error = Error::new(
            "agent_stopped",
            "this agent is stopped; start a new agent for more work",
        );
        error.context.insert("agent_id".into(), json!(agent.id));
        return Err(error);
    }
    state::idle(doc, &agent.id)?;
    if agent.state != State::Active
        || agent.verification != Verification::Verified
        || agent.checkout != *checkout
        || host_id.is_some_and(|host| host != agent.host_id)
    {
        let mut error = Error::new(
            "agent_unverified",
            "this agent's host thread is not verified in this workspace's checkout",
        );
        error.context.insert("agent_id".into(), json!(agent.id));
        return Err(error);
    }
    Ok(agent)
}

/// Saves the intent of a start, message or archiving stop and reserves its
/// agent record. Host I/O follows only after this is published.
#[expect(
    clippy::too_many_arguments,
    reason = "One admission freezes the caller's intent with its workspace, host and context together"
)]
pub(crate) fn admit(
    doc: &Document,
    name: &str,
    input: &Input,
    checkout: &Binding,
    kind: &str,
    host: &HostInfo,
    manager: &str,
    context: &str,
) -> Result<(Document, Operation)> {
    if name != "agent_stop" && doc.work_status.terminal() {
        return Err(Error::new(
            "work_terminal",
            "the workspace's task is complete or cancelled; reopen it before starting or messaging agents",
        ));
    }
    let mut next = doc.clone();
    let agent = if name == "agent_start" {
        if doc.agents.len() >= state::AGENTS {
            return Err(Error::new(
                "agent_capacity",
                "a workspace keeps at most 64 agents",
            ));
        }
        Agent {
            id: id()?,
            workspace_id: doc.workspace_id.clone(),
            kind: kind.into(),
            host: input.host.clone(),
            host_id: host.id.clone(),
            thread_id: String::new(),
            session_id: None,
            checkout: checkout.clone(),
            model: input.model.clone(),
            state: State::Starting,
            verification: Verification::Unverified,
            operation_sequence: 0,
            started_at: now(),
            updated_at: now(),
        }
    } else {
        let mut agent = ready(doc, input, checkout, Some(&host.id))?.clone();
        advance(&mut agent, input.if_operation_sequence)?;
        agent
    };
    let operation = Operation {
        id: id()?,
        request_id: input.request_id.clone().map_or_else(id, Ok)?,
        digest: request_digest(name, input)?,
        agent_id: agent.id.clone(),
        kind: name.into(),
        manager_id: manager.into(),
        phase: Phase::Accepted,
        sending: false,
        cancellation_requested: false,
        pending_effect: None,
        thread_id: (!agent.thread_id.is_empty()).then(|| agent.thread_id.clone()),
        turn_id: None,
        delivery: None,
        error: None,
        acknowledged_unknown: None,
        created_at: now(),
        updated_at: now(),
        context_revision: doc.revision,
        context_digest: crate::features::task::digest(&context)?,
        prompt_digest: input
            .prompt
            .as_ref()
            .map(crate::features::task::digest)
            .transpose()?,
        prompt_bytes: input.prompt.as_ref().map_or(0, String::len),
    };
    next.agents.insert(agent.id.clone(), agent);
    next.agent_operations
        .insert(operation.id.clone(), operation.clone());
    state::validate(&next)?;
    Ok((next, operation))
}

/// `operation cancel` for an agent request: cancels unsent phases, or with a
/// reason acknowledges an unknown outcome. It transmits nothing.
pub(crate) fn cancel(
    doc: &Document,
    id: &str,
    reason: Option<&str>,
    origin: Origin,
) -> Result<Document> {
    let mut next = doc.clone();
    let op = next
        .agent_operations
        .get_mut(id)
        .ok_or_else(|| Error::new("operation_missing", "operation ID is not registered"))?;
    match op.phase {
        Phase::Succeeded | Phase::Failed | Phase::Cancelled => return Ok(next),
        Phase::OutcomeUnknown if op.acknowledged_unknown.is_some() => return Ok(next),
        Phase::OutcomeUnknown => {
            if op.sending {
                let mut error = Error::new(
                    "agent_busy",
                    "a host call is still in flight; wait for its bounded outcome",
                );
                error.context.insert("operation_id".into(), json!(op.id));
                return Err(error);
            }
            let reason = reason
                .map(str::trim)
                .filter(|reason| !reason.is_empty() && reason.len() <= 8192)
                .ok_or_else(|| {
                    Error::new(
                        "invocation",
                        "this agent request's outcome is unknown; acknowledge it with --reason TEXT (at most 8 KiB)",
                    )
                })?;
            op.acknowledged_unknown = Some(Acknowledgement {
                reason: reason.into(),
                origin,
                at: now(),
            });
        }
        _ => {
            op.cancellation_requested = true;
            op.phase = if op.sending {
                Phase::OutcomeUnknown
            } else {
                Phase::Cancelled
            };
            op.error = Some(
                if op.sending {
                    "cancelled_with_uncertain_host_effect"
                } else {
                    "cancelled_before_send"
                }
                .into(),
            );
        }
    }
    op.updated_at = now();
    if !op.reserving() || op.acknowledged_unknown.is_some() && op.thread_id.is_none() {
        let agent = op.agent_id.clone();
        release(&mut next, &agent);
    }
    // A cancellation settles an operation, so the per-workspace bound applies here too.
    retain(&mut next);
    Ok(next)
}

/// Removes a reserved agent that never received a thread identity.
pub(crate) fn release(doc: &mut Document, agent: &str) {
    let reserved = doc.agent_operations.values().any(|op| {
        op.agent_id == agent
            && (op.phase.active()
                || op.phase == Phase::OutcomeUnknown && op.acknowledged_unknown.is_none())
    });
    if !reserved
        && doc
            .agents
            .get(agent)
            .is_some_and(|a| a.thread_id.is_empty())
    {
        doc.agents.remove(agent);
    }
}

/// Keeps the newest settled operations plus every unresolved one.
pub(crate) fn retain(doc: &mut Document) {
    let mut settled: Vec<_> = doc
        .agent_operations
        .values()
        .filter(|op| !op.blocking())
        .map(|op| (op.updated_at, op.id.clone()))
        .collect();
    settled.sort();
    let excess = settled.len().saturating_sub(SETTLED);
    for (_, id) in settled.into_iter().take(excess) {
        if let Some(operation) = doc.agent_operations.remove(&id) {
            // An evicted acknowledged start may be the last intent keeping
            // an empty reserved record valid; release it with the intent.
            release(doc, &operation.agent_id);
            doc.agent_expired.push(operation.request_id);
        }
    }
    let excess = doc.agent_expired.len().saturating_sub(EXPIRED);
    doc.agent_expired.drain(..excess);
}
