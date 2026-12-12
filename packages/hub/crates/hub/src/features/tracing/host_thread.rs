//! Trace host-thread receipts without treating delivery as turn completion.

use super::{
    Coverage, Kind, Outcome, Source, Span, derived_id, model_id, settings,
    storage::{Store, validate_id},
};
use crate::{
    features::agents::model::{Agent, Operation, Phase, State},
    workspaces::{Error, Result, storage},
};
use std::{
    fs::File,
    path::{Path, PathBuf},
    time::Instant,
};

pub(crate) struct Capture {
    root: PathBuf,
    request: Span,
    started: Instant,
    _lease: File,
}

impl Capture {
    pub(crate) fn begin(
        root: &Path,
        workspace: &str,
        agent: &str,
        requested_model: Option<&str>,
        operation: &Operation,
    ) -> Result<Option<Self>> {
        let settings = settings(root)?;
        if settings.disabled {
            return Ok(None);
        }
        validate_id(&operation.id)?;
        validate_id(&operation.agent_id)?;
        let project = storage::root_id(root)?;
        let store = Store::open(root, true)?.expect("trace store was created");
        let session = store.read(&operation.agent_id)?.unwrap_or_else(|| Span {
            started_at: operation.created_at,
            tags: settings.tags,
            requested_model: model_id(requested_model),
            ..Span::session(
                operation.agent_id.clone(),
                project.clone(),
                workspace,
                agent,
                Source::HostThread,
            )
        });
        if session.kind != Kind::Session
            || session.source != Source::HostThread
            || session.project_id != project
            || session.workspace_id != workspace
            || store.read(&operation.id)?.is_some()
        {
            return Err(Error::new(
                "trace_identity",
                "The host operation has conflicting trace metadata",
            ));
        }
        let request = Span {
            started_at: operation.created_at,
            requested_model: model_id(requested_model),
            ..session.child(operation.id.clone(), Kind::Request)
        };
        let lease = store.lease(&request.id)?;
        store.write(&session)?;
        store.write(&request)?;
        Ok(Some(Self {
            root: root.to_owned(),
            request,
            started: Instant::now(),
            _lease: lease,
        }))
    }

    pub(crate) fn finish(mut self, operation: &Operation, agent: Option<&Agent>) -> Result<()> {
        let store = Store::open(&self.root, false)?.ok_or_else(unavailable)?;
        let mut session = store.read(&operation.agent_id)?.ok_or_else(unavailable)?;
        let outcome = match operation.phase {
            Phase::Succeeded => Outcome::Completed,
            Phase::Cancelled => Outcome::Cancelled,
            Phase::Failed => Outcome::Failed,
            _ => Outcome::Incomplete,
        };
        if outcome != Outcome::Incomplete {
            self.request.finish(outcome, self.started.elapsed());
        }
        if agent.is_some_and(|agent| agent.state == State::Stopped) {
            session.outcome = Outcome::Completed;
            session.ended_at = Some(operation.updated_at);
        } else if operation.kind == "agent_start"
            && operation.thread_id.is_none()
            && matches!(outcome, Outcome::Failed | Outcome::Cancelled)
        {
            session.outcome = outcome;
            session.ended_at = Some(operation.updated_at);
        }
        if let Some(turn) = &operation.turn_id {
            let id = derived_id(&format!("host-turn\0{}\0{turn}", session.id));
            if store.read(&id)?.is_none() {
                store.write(&Span {
                    activity_coverage: Coverage::Partial,
                    requested_model: self.request.requested_model.clone(),
                    ..session.child(id, Kind::Turn)
                })?;
            }
        }
        store.write(&session)?;
        store.write(&self.request)
    }
}

fn unavailable() -> Error {
    Error::new(
        "trace_unavailable",
        "The host-thread trace intent is unavailable",
    )
}
