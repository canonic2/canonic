//! Agent record integrity, selection and verification, with no host I/O.

use super::model::{Agent, Observation, Operation, State, Status, Verification};
use crate::features::task::model::Document;
use crate::workspaces::model::Binding;
use crate::workspaces::{Error, Result};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

/// The most agents one workspace keeps.
pub(crate) const AGENTS: usize = 64;

/// A host thread's project-wide identity: adapter, logical host and thread.
pub(crate) fn key(kind: &str, host_id: &str, thread_id: &str) -> Result<String> {
    crate::features::task::digest(&(kind, host_id, thread_id))
}

/// Verified thread identities of `doc`, for the project-wide binding index.
pub(crate) fn bindings(doc: &Document) -> Result<BTreeMap<String, String>> {
    doc.agents
        .values()
        .filter(|a| a.verification == Verification::Verified && !a.thread_id.is_empty())
        .map(|a| Ok((key(&a.kind, &a.host_id, &a.thread_id)?, a.id.clone())))
        .collect()
}

fn bounded(text: Option<&str>, bytes: usize) -> bool {
    text.is_none_or(|text| text.len() <= bytes && !text.chars().any(char::is_control))
}

pub(crate) fn validate(doc: &Document) -> Result<()> {
    if doc.agent_operations.len() > 4096 {
        return Err(Error::new(
            "agent_capacity",
            "too many retained agent operations",
        ));
    }
    if doc.agents.len() > AGENTS {
        return Err(Error::new(
            "agent_capacity",
            "a workspace keeps at most 64 agents",
        ));
    }
    let mut keys = BTreeSet::new();
    for (id, a) in &doc.agents {
        if id != &a.id
            || !crate::workspaces::model::valid_id(id)
            || a.workspace_id != doc.workspace_id
            || super::adapter(&a.kind).is_err()
        {
            return Err(Error::new(
                "corrupt_state",
                "agent identity or kind is invalid",
            ));
        }
        if !bounded(Some(&a.thread_id), 512)
            || !bounded(Some(&a.host_id), 512)
            || !bounded(a.session_id.as_deref(), 512)
            || !bounded(a.host.as_deref(), 4096)
            || !bounded(a.model.as_deref(), 512)
        {
            return Err(Error::new(
                "corrupt_state",
                "agent identity, host or model exceeds its bound",
            ));
        }
        let reserved = doc
            .agent_operations
            .values()
            .any(|op| op.agent_id == a.id && op.reserving());
        if (a.thread_id.is_empty() || a.state == State::Starting) && !reserved {
            return Err(Error::new(
                "corrupt_state",
                "an agent without a verified thread requires a retained start",
            ));
        }
        if !a.thread_id.is_empty() && !keys.insert(key(&a.kind, &a.host_id, &a.thread_id)?) {
            return Err(Error::new(
                "agent_bound",
                "this host thread already belongs to another agent of this workspace",
            ));
        }
    }
    for (id, op) in &doc.agent_operations {
        if op.prompt_bytes > super::capabilities::PROMPT_LIMIT
            || op
                .acknowledged_unknown
                .as_ref()
                .is_some_and(|ack| ack.reason.len() > 8192)
            || !bounded(op.thread_id.as_deref(), 512)
            || !bounded(op.turn_id.as_deref(), 512)
        {
            return Err(Error::new(
                "corrupt_state",
                "agent operation metadata exceeds its bound",
            ));
        }
        if id != &op.id
            || !crate::workspaces::model::valid_id(id)
            || !crate::workspaces::model::valid_id(&op.request_id)
            || (op.blocking() && !doc.agents.contains_key(&op.agent_id))
        {
            return Err(Error::new(
                "corrupt_state",
                "agent operation has an invalid or missing identity",
            ));
        }
    }
    Ok(())
}

pub(crate) fn selected<'a>(doc: &'a Document, id: Option<&str>) -> Result<&'a Agent> {
    let id = id.ok_or_else(|| Error::new("invocation", "name the agent ID"))?;
    doc.agents.get(id).ok_or_else(|| {
        let mut error = Error::new(
            "agent_not_found",
            "this workspace has no agent with that ID; list its agents with hub agent list",
        );
        error.context.insert("agent_id".into(), json!(id));
        error
    })
}

/// The operation that still blocks another outward request on `agent`.
pub(crate) fn blocked<'a>(doc: &'a Document, agent: &str) -> Option<&'a Operation> {
    doc.agent_operations
        .values()
        .find(|op| op.agent_id == agent && op.blocking())
}

/// Refuses another outward request while `agent` has one in progress or an
/// unacknowledged unknown outcome.
pub(crate) fn idle(doc: &Document, agent: &str) -> Result<()> {
    let Some(op) = blocked(doc, agent) else {
        return Ok(());
    };
    let (code, message) = if op.phase == super::model::Phase::OutcomeUnknown {
        (
            "agent_outcome_unknown",
            "the agent's last request has an unknown outcome; inspect it with hub operation show, or acknowledge it with hub operation cancel --reason",
        )
    } else {
        (
            "agent_busy",
            "another request on this agent is still in progress; inspect it with hub operation show",
        )
    };
    let mut error = Error::new(code, message);
    error.context.insert("operation_id".into(), json!(op.id));
    error.context.insert("agent_id".into(), json!(agent));
    Err(error)
}

/// Marks `proof` verified only for this exact thread in this exact checkout.
pub(crate) fn verify(proof: &mut Observation, checkout: &Binding, thread_id: &str) -> Result<()> {
    if proof.thread_id != thread_id {
        return Err(Error::new(
            "agent_unverified",
            "the host returned another thread",
        ));
    }
    // Bindings compare canonical paths only; no filesystem identity is involved.
    let observed = proof
        .workspace
        .as_ref()
        .and_then(|path| crate::workspaces::storage::binding(path).ok());
    proof.verification = if observed.as_ref() == Some(checkout) {
        Verification::Verified
    } else {
        Verification::Mismatch
    };
    if proof.verification != Verification::Verified {
        return Err(Error::new(
            "agent_workspace",
            "the host thread is not rooted in this workspace's checkout",
        ));
    }
    Ok(())
}

/// One agent as `agent list` and `agent show` report it.
pub(crate) fn record_view(a: &Agent, observation: Option<&Observation>, sequence: u64) -> Value {
    let mut value = json!(a);
    value["observation_sequence"] = json!(sequence);
    if let Some(o) = observation {
        value["observation"] = json!(o);
        value["verification"] = json!(o.verification);
        value["status"] = json!(o.status);
        value["original_status"] = json!(o.original_status);
        value["observed_at"] = json!(o.observed_at);
    } else {
        value["status"] = json!(Status::Unknown);
    }
    value
}
