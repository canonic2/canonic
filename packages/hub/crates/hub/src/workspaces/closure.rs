//! Durable workspace closure, shared launch admission and inspectable outcomes.

use super::model::{CleanupSelection, Error, Registry, Result};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

#[cfg(unix)]
pub(crate) mod caller;
#[cfg(unix)]
mod owner;
#[cfg(test)]
#[cfg(unix)]
mod tests;

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Phase {
    AwaitingSessionExit,
    DrainingSession,
    VerifyingCleanup,
    Removing,
    Succeeded,
    Blocked,
    Cancelled,
}

impl Phase {
    fn active(self) -> bool {
        !matches!(self, Self::Succeeded | Self::Blocked | Self::Cancelled)
    }
}

/// What a closure removes after its session exits.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Removal {
    pub(crate) reviewed_stops: Option<Vec<String>>,
    /// Legacy checkout-only deletion, used when `selection` is absent.
    pub(crate) delete_checkout: bool,
    pub(crate) discard_changes: bool,
    pub(crate) selection: Option<CleanupSelection>,
}

impl Removal {
    pub(crate) fn deletes(&self) -> bool {
        self.delete_checkout || self.selection.as_ref().is_some_and(|s| !s.is_empty())
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Record {
    pub(crate) id: String,
    pub(crate) workspace_id: String,
    pub(crate) manager_id: String,
    pub(crate) removal_request: String,
    pub(crate) root_execution: String,
    pub(crate) family: Vec<String>,
    pub(crate) delete_checkout: bool,
    #[serde(default)]
    pub(crate) discard_changes: bool,
    /// The removal's resource selection; a closure saved before removal took one
    /// deletes at most its checkout, as `delete_checkout` says.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) selection: Option<CleanupSelection>,
    pub(crate) confirm: Option<String>,
    pub(crate) allow_self_stop: bool,
    pub(crate) phase: Phase,
    /// The latest blocked outcome, retained internally until a retry settles.
    pub(crate) failure: Option<Error>,
}

impl Record {
    pub(crate) fn offline_view(&self, state: &Registry) -> Value {
        let mut value = self.view(state);
        value["live"] = json!(false);
        value["observation"] = json!("offline");
        if self.active() {
            value["saved_state"] = json!(self.phase);
            value["reconciliation"] = json!("pending");
            value["message"] = json!(
                "Closure ownership is offline; the next Hub command resumes this exact closure."
            );
        }
        value
    }
    pub(crate) fn active(&self) -> bool {
        self.phase.active()
    }

    pub(crate) fn barrier(&self) -> bool {
        !matches!(self.phase, Phase::Succeeded | Phase::Cancelled)
    }

    /// Blocked with no removal left running or unresolved, so cancelling it succeeds.
    pub(crate) fn cancellable_block(&self, state: &Registry) -> bool {
        self.phase == Phase::Blocked
            && state
                .operations
                .get(&self.removal_request)
                .is_none_or(|operation| {
                    matches!(
                        operation.phase,
                        super::model::Phase::Failed | super::model::Phase::Cancelled
                    )
                })
    }

    /// Blocked because what it would delete differs from what was confirmed.
    /// A retry succeeds only once the checkout matches the confirmation again.
    pub(crate) fn stale_approval(&self) -> bool {
        self.phase == Phase::Blocked
            && self.failure.as_ref().is_some_and(|failure| {
                matches!(
                    failure.code.as_str(),
                    "inventory_changed" | "checkout_changed"
                )
            })
    }

    pub(crate) fn removal(&self) -> Removal {
        Removal {
            delete_checkout: self.delete_checkout,
            discard_changes: self.discard_changes,
            selection: self.selection.clone(),
            reviewed_stops: None,
        }
    }

    /// Whether the closure deletes any resource, which needs a confirmed inventory.
    pub(crate) fn deletes(&self) -> bool {
        self.removal().deletes()
    }

    fn resources(&self) -> Value {
        let action = |delete: bool| if delete { "delete" } else { "retain" };
        let selection = self.selection.clone().unwrap_or(CleanupSelection {
            worktree: self.delete_checkout,
            ..CleanupSelection::default()
        });
        json!({"registration":"remove","checkout":action(selection.worktree),
            "branches":action(selection.branches),"data":action(selection.data),"history":"retain"})
    }

    pub(crate) fn view(&self, state: &Registry) -> Value {
        let message = match self.phase {
            Phase::Succeeded => "Workspace removal completed after verified session cleanup.",
            Phase::Cancelled => {
                "Closure cancelled before removal. Launch admission is open; stops already requested are not undone."
            }
            _ if self.allow_self_stop => {
                "Closure accepted; Hub stops the owned session and verifies cleanup before removal. The final response may be lost."
            }
            _ => {
                "Closure accepted. Finish the response and end the session; Hub drains its owned children and removes the workspace without another removal call."
            }
        };
        let mut result = json!({
            "closing": self.barrier(), "workspace":self.workspace_id,
            "request_id":self.id,"generation_id":self.id,
            "state":self.phase,"delete_checkout":self.delete_checkout,"discard_changes":self.discard_changes,
            "ends_session":self.allow_self_stop,"graceful_exit_supported":false,
            "retry_required":false,"session_execution":self.root_execution,
            "owned_executions":self.family,
            "resources":self.resources(),
            "message":message,
            "operation":{"id":self.id,"generation_id":self.id,"workspace_id":self.workspace_id,
                "phase":match self.phase { Phase::Succeeded=>"succeeded",Phase::Cancelled=>"cancelled",Phase::Blocked=>"recovery_required",_=>"effect_pending" }},
        });
        if let Some(workspace) = state.workspaces.get(&self.workspace_id) {
            result["address"] = json!(state.address(workspace));
        }
        if self.phase == Phase::Blocked
            && let Some(error) = &self.failure
        {
            result["code"] = json!(error.code);
            result["message"] = json!(error.message);
            result["blockers"] = json!(error.context);
        }
        if self.stale_approval() {
            result["message"] = json!(format!(
                "What this closure would delete changed after it was confirmed. It completes on a later retry if the checkout matches the confirmation again; otherwise cancel it with `hub operation cancel {0} --generation {0}`, then review and confirm the removal again from outside the workspace.",
                self.id
            ));
        }
        result
    }
}

#[cfg(unix)]
pub(crate) fn admit(state: &Registry, workspace: &str) -> Result<()> {
    if state.closures.get(workspace).is_some_and(Record::barrier) {
        return Err(Error::new(
            "cleanup_pending",
            "workspace closure has closed launch admission; inspect its closure with hub workspace show",
        ));
    }
    Ok(())
}

/// The coordinator's internal removal identity cannot authorize another effect.
pub(crate) fn removal_request(
    state: &Registry,
    request: &str,
    selector: &str,
    delete_checkout: bool,
    selection: Option<&CleanupSelection>,
    discard_changes: bool,
    confirm: Option<&str>,
) -> Result<()> {
    if let Some(close) = state
        .closures
        .values()
        .find(|close| close.removal_request == request)
        && (!matches!(close.phase, Phase::Removing | Phase::Succeeded)
            || close.discard_changes != discard_changes
            || close.delete_checkout != delete_checkout
            || close.selection.as_ref() != selection
            || close.confirm.as_deref() != confirm
            || !state.selects(&state.workspaces[&close.workspace_id], selector))
    {
        return Err(Error::new(
            "request_conflict",
            "the closure's removal identity is reserved for its frozen resource selection after verified cleanup",
        ));
    }
    Ok(())
}

pub(crate) fn valid(state: &Registry) -> bool {
    use super::model::valid_id;
    state.closures.iter().all(|(workspace, close)| {
        workspace == &close.workspace_id
            && state.workspaces.contains_key(workspace)
            && [
                &close.id,
                &close.manager_id,
                &close.removal_request,
                &close.root_execution,
            ]
            .into_iter()
            .all(|id| valid_id(id))
            && !close.family.is_empty()
            && close.family.len() <= 128
            && close.family.iter().all(|id| valid_id(id))
            && close.family.contains(&close.root_execution)
            && (!close.discard_changes
                || close.delete_checkout
                || close.selection.as_ref().is_some_and(|s| s.worktree))
            && close.selection.as_ref().is_none_or(|s| !s.history)
            && (!close.deletes()
                || close.confirm.as_ref().is_some_and(|digest| {
                    digest.len() == 64 && digest.bytes().all(|b| b.is_ascii_hexdigit())
                }))
    })
}
