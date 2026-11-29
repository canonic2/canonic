//! `operation show` for agent requests. For an unknown outcome it queries the
//! exact saved receipts and never replays an effect.

use super::{Backend, Engine, Error, Operation, Phase, Reply, Request, Result, State, Value, json};
use crate::features::agents::{capabilities, read, state};
use crate::workspaces::{engine::lock, model::Workspace};

fn unchanged(view: &mut Value, reason: &str) {
    view["reconciled"] = json!(false);
    view["reconcile_reason"] = json!(reason);
}

impl Engine {
    /// The view of agent operation `id`, or `None` when no workspace retains
    /// it. With `reconcile`, an unknown outcome is checked against its host.
    pub(crate) fn agent_operation(&self, id: &str, reconcile: bool) -> Result<Option<Value>> {
        let Some(workspace) = read::locate(&self.version().state, id).cloned() else {
            return Ok(None);
        };
        let (_, doc) = self.content_read(&workspace.id)?;
        let Some(op) = doc.agent_operations.get(id) else {
            return Ok(None);
        };
        let address = self.version().state.address(&workspace);
        let mut view = read::operation_view(&address, &workspace, &doc, op, true);
        if !reconcile || op.phase != Phase::OutcomeUnknown || op.acknowledged_unknown.is_some() {
            return Ok(Some(view));
        }
        let Some(agent) = doc.agents.get(&op.agent_id) else {
            unchanged(&mut view, "The operation's agent is no longer retained.");
            return Ok(Some(view));
        };
        if op.thread_id.is_none() {
            unchanged(
                &mut view,
                "No exact thread identity was received and the host has no request-key lookup.",
            );
            return Ok(Some(view));
        }
        let Some(host) = &agent.host else {
            unchanged(&mut view, "The agent has no host to ask.");
            return Ok(Some(view));
        };
        if !capabilities::is_available(&capabilities::capabilities(&agent.kind, true)?, "reconcile")
        {
            unchanged(&mut view, "This kind of agent cannot reconcile requests.");
            return Ok(Some(view));
        }
        let mut backend = match read::connect(&agent.kind, host) {
            Ok(backend) => backend,
            Err(error) => {
                unchanged(&mut view, &error.message);
                return Ok(Some(view));
            }
        };
        self.reconcile_with_backend(&workspace, id, backend.as_mut())
            .map(Some)
    }

    #[expect(
        clippy::too_many_lines,
        reason = "One read-only host query sequence publishes only exact saved receipts"
    )]
    pub(crate) fn reconcile_with_backend(
        &self,
        workspace: &Workspace,
        id: &str,
        backend: &mut dyn Backend,
    ) -> Result<Value> {
        let (_, doc) = self.content_read(&workspace.id)?;
        let op: Operation = doc
            .agent_operations
            .get(id)
            .cloned()
            .ok_or_else(|| Error::new("operation_missing", "operation ID is not registered"))?;
        let address = lock(&self.store)?.state.address(workspace);
        let mut view = read::operation_view(&address, workspace, &doc, &op, true);
        if op.sending || op.phase != Phase::OutcomeUnknown {
            unchanged(
                &mut view,
                "The operation has no unknown outcome to reconcile.",
            );
            return Ok(view);
        }
        let Some(thread) = &op.thread_id else {
            unchanged(
                &mut view,
                "No exact thread receipt is available; the outcome remains unknown.",
            );
            return Ok(view);
        };
        let later_unsent = match op.pending_effect.as_deref() {
            Some("start") => op.prompt_bytes > 0,
            Some("turn") if op.turn_id.is_some() && op.delivery.is_some() => false,
            _ => {
                unchanged(
                    &mut view,
                    "The host cannot prove this exact effect from the retained receipts; nothing was resent.",
                );
                return Ok(view);
            }
        };
        let agent = doc.agents.get(&op.agent_id).cloned().ok_or_else(|| {
            Error::new("agent_not_found", "the operation's agent is not retained")
        })?;
        if backend.info().id != agent.host_id {
            return Err(Error::new(
                "agent_unverified",
                "reconciliation reached another host",
            ));
        }
        capabilities::available(&backend.info().capabilities, "reconcile")?;
        let Reply::Observation(mut proof) = backend.request(Request::Inspect {
            thread_id: thread.clone(),
        })?
        else {
            return Err(Error::new(
                "agent_unavailable",
                "the host omitted the thread's metadata",
            ));
        };
        if proof.host_id != agent.host_id {
            return Err(Error::new(
                "agent_unverified",
                "the thread belongs to another host",
            ));
        }
        state::verify(&mut proof, &workspace.checkout, thread)?;
        if op.pending_effect.as_deref() == Some("turn") {
            let turn = op.turn_id.as_ref().expect("saved receipt");
            let Reply::TurnFound {
                thread_id,
                turn_id,
                found,
            } = backend.request(Request::LookupTurn {
                thread_id: thread.clone(),
                turn_id: turn.clone(),
            })?
            else {
                return Err(Error::new(
                    "agent_unavailable",
                    "the host omitted the turn lookup",
                ));
            };
            if &thread_id != thread || &turn_id != turn {
                return Err(Error::new(
                    "agent_unavailable",
                    "the turn lookup returned another receipt",
                ));
            }
            if !found {
                unchanged(
                    &mut view,
                    "The bounded host query did not find the saved turn; absence is not proven and the outcome remains unknown.",
                );
                return Ok(view);
            }
        }
        let mut observed = op.clone();
        // Reconciliation cancels later unsent phases rather than executing them.
        observed.phase = if later_unsent {
            Phase::Cancelled
        } else {
            Phase::Succeeded
        };
        observed.cancellation_requested |= later_unsent;
        observed.error = None;
        observed.pending_effect = None;
        observed.updated_at = crate::workspaces::model::now();
        let next = {
            let workspace_lock = self.workspace_lock(&workspace.id)?;
            let _workspace = lock(&workspace_lock)?;
            let content = self.content_snapshot(&workspace.id)?;
            let current = content.load()?;
            if current.agent_operations.get(id) != Some(&op)
                || current.agents.get(&op.agent_id) != Some(&agent)
            {
                return Err(Error::new(
                    "agent_conflict",
                    "the operation or its agent changed during reconciliation; show it again",
                ));
            }
            let mut next = current.clone();
            let record = next.agents.get_mut(&op.agent_id).expect("saved agent");
            record.thread_id.clone_from(thread);
            record.session_id.clone_from(&proof.session_id);
            record.verification = proof.verification;
            if record.state == State::Starting {
                record.state = State::Active;
            }
            record.updated_at = crate::workspaces::model::now();
            next.agent_operations
                .insert(op.id.clone(), observed.clone());
            crate::features::agents::operations::retain(&mut next);
            content.publish(self, &next)?;
            next
        };
        let mut view = read::operation_view(&address, workspace, &next, &observed, true);
        view["reconciled"] = json!(true);
        view["unsent_phases_cancelled"] = json!(later_unsent);
        Ok(view)
    }
}
