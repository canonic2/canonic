//! Private record envelope. The snapshot alone is eligible for wire encoding.

use super::{InputHistory, RequestContext, RpcError, Snapshot, State, Timestamp, fault, task};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::time::Duration;

pub(super) fn valid_owner(owner: &str) -> bool {
    !owner.is_empty() && owner.len() <= 256 && !owner.chars().any(char::is_control)
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Modes {
    form: bool,
    url: bool,
}

impl Modes {
    pub(super) fn from_context(context: &RequestContext) -> Self {
        Self {
            form: context.require_form().is_ok(),
            url: context.capabilities["elicitation"]["url"].is_object(),
        }
    }

    pub(super) fn allows(&self, snapshot: &Snapshot) -> bool {
        snapshot.allows_modes(self.form, self.url)
    }
}

#[derive(Clone, Serialize)]
pub(super) struct Record {
    pub owner: String,
    pub producer: String,
    pub contract: String,
    pub snapshot: Snapshot,
    pub history: InputHistory,
    pub accepted: Option<Value>,
    pub data: Value,
    pub elapsed: Duration,
    pub cancelled: bool,
    pub modes: Modes,
}

impl Record {
    pub(super) fn live(&self, clock: &Timestamp) -> Result<(), RpcError> {
        match self.snapshot.ensure_live(clock) {
            Ok(()) => Ok(()),
            Err(task::TaskError::Expired) => Err(task::not_found()),
            Err(_) => Err(fault()),
        }
    }

    pub(super) fn successor(&self, state: State, clock: &Timestamp) -> Result<Self, RpcError> {
        let metadata = self
            .snapshot
            .updated_metadata(clock.clone())
            .map_err(|_| fault())?;
        let snapshot = Snapshot::new(metadata, state).map_err(|_| fault())?;
        self.snapshot
            .validate_successor(&snapshot, clock)
            .map_err(|_| fault())?;
        if !self.modes.allows(&snapshot) {
            return Err(fault());
        }
        Ok(Self {
            snapshot,
            accepted: None,
            ..self.clone()
        })
    }

    pub(super) fn check_output(&self, catalog: &crate::Catalog) -> Result<(), RpcError> {
        catalog
            .result_schema(&self.producer)
            .ok_or_else(fault)?
            .validate_snapshot(&self.snapshot)
            .map_err(|_| fault())
    }

    pub(super) fn issue(&mut self, options: &task::TaskOptions) -> Result<(), RpcError> {
        for key in self.snapshot.pending_keys() {
            self.history.issue(key, options).map_err(|_| fault())?;
        }
        // Leave a full snapshot plus room for input, answers and bookkeeping.
        crate::json::measure(&self.history, task::MAX_SNAPSHOT_BYTES / 2, &|| Ok(()))
            .map_err(|_| fault())?;
        Ok(())
    }
}
