//! Revised checkout selections preserve task identity and immutable attempts.
pub(crate) mod view;
use crate::checkout::git;
use crate::workspaces::engine::{Engine, lock};
use crate::workspaces::model::{
    Error, Operation, Phase, PreparationRequest, Result, RuntimeState, Workspace,
};
use crate::workspaces::storage;
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    path::Path,
    sync::{Arc, atomic::Ordering},
};

/// Freeze the selected workspace and attempt before sending the existing
/// pinned manager request. Admission independently checks these same pins.
pub(crate) fn pin(
    root: &Path,
    workspace: Option<&str>,
    operation: Option<&str>,
    generation: Option<&str>,
) -> Result<(String, String, String)> {
    match (operation, generation) {
        (Some(operation), Some(generation)) => Ok((
            crate::workspaces::select(root, workspace)?,
            operation.into(),
            generation.into(),
        )),
        (None, None) => {
            let _trace = crate::interface::trace::span("checkout.preparation_pin");
            let state = storage::Store::snapshot(root)?;
            let selector = match workspace {
                Some(workspace) => workspace.to_owned(),
                None => crate::workspaces::select_registered(
                    &state,
                    &crate::workspaces::project::working_directory()?,
                )?,
            };
            let workspace = crate::execution::coordination::select_workspace(&state, &selector)?;
            let attempt = state
                .operations
                .get(&workspace.operation_id)
                .ok_or_else(|| {
                    Error::new(
                        "operation_missing",
                        "The workspace's current preparation operation is missing",
                    )
                })?;
            Ok((
                workspace.id,
                attempt.id.clone(),
                attempt.generation_id.clone(),
            ))
        }
        _ => Err(Error::new(
            "preparation_arguments",
            "pass operation and generation together to pin a preparation attempt",
        )),
    }
}

/// An unkeyed retry starts a new request. A revised selection creates a new
/// attempt and can be keyed by the selection itself.
pub(crate) fn request_id(selection: &PreparationRequest) -> Result<String> {
    if retries(selection) {
        crate::workspaces::model::id()
    } else {
        Ok(request_digest(&json!({"revision_selection":selection})))
    }
}

fn request_digest(value: &Value) -> String {
    let digest = crate::execution::process::digest(value).expect("JSON preparation digest");
    digest[..32].to_owned()
}

impl Engine {
    #[expect(
        clippy::too_many_lines,
        reason = "One admission transaction holds workspace ownership across provider inspection without holding the registry lock"
    )]
    pub(crate) fn prepare_workspace(
        self: &Arc<Self>,
        selector: &str,
        selection: &PreparationRequest,
        request: &str,
    ) -> Result<Value> {
        crate::workspaces::model::creation_arguments("preparation", request)?;
        if !crate::workspaces::model::valid_id(&selection.operation)
            || !crate::workspaces::model::valid_id(&selection.generation)
        {
            return Err(Error::new(
                "preparation_arguments",
                "operation and generation must be exact 32-digit IDs",
            ));
        }
        let workspace_id = {
            let store = lock(&self.store)?;
            store.state.live_workspace(selector)?.id.clone()
        };
        let mutex = self.workspace_lock(&workspace_id)?;
        let guard = lock(&mutex)?;
        let (workspace, previous, root) = {
            let store = lock(&self.store)?;
            store.state.refuse_retained_request(request)?;
            if let Some(existing) = store.state.requested_operation(request) {
                check_retry(existing, &workspace_id, selection)?;
                drop(store);
                drop(guard);
                return self.operation(request);
            }
            let workspace = store.state.workspaces[&workspace_id].clone();
            let previous = store.state.operations[&workspace.operation_id].clone();
            if workspace.removal.is_some()
                || previous.id != selection.operation
                || previous.generation_id != selection.generation
            {
                return Err(Error::new(
                    "stale_operation",
                    "select the workspace's current blocked preparation operation and generation",
                ));
            }
            if retries(selection) && previous.phase == Phase::Cancelled {
                return Err(Error::new(
                    "preparation_cancelled",
                    "This preparation was cancelled. Inspect the workspace before selecting a new revision or removing it.",
                ));
            }
            if super::hooks::interrupted(&previous) {
                return Err(Error::new(
                    "workspace_hook_interrupted",
                    "The interrupted checkout command has an unknown outcome. Inspect its effects and remove the incomplete workspace before creating a replacement.",
                ));
            }
            let hook_retry = super::hooks::retryable(&previous);
            if hook_retry && !retries(selection) {
                return Err(Error::new(
                    "preparation_blocked",
                    "retry the recorded checkout hook without changing the prepared revision",
                ));
            }
            if previous.phase == Phase::Succeeded && managed(&previous) {
                if retries(selection) {
                    // Nothing is left to prepare, so the reply is the ready
                    // checkout and no request is recorded.
                    drop(store);
                    drop(guard);
                    return self.operation(&previous.id);
                }
                return Err(Error::new(
                    "preparation_ready",
                    "this workspace's checkout is already prepared, so its starting revision cannot change; create another workspace to start from a different revision",
                ));
            }
            if !blocked_managed(&workspace, &previous) {
                return Err(Error::new(
                    "preparation_blocked",
                    "only a blocked managed checkout can be prepared; inspect workspace status and the original operation",
                ));
            }
            if crate::workspaces::removal::pending_cleanup(&store.state, &workspace.id, None) {
                return Err(Error::new(
                    "cleanup_pending",
                    "settle the workspace's selected cleanup before revising preparation",
                ));
            }
            if retries(selection) && selection_required(&previous) {
                return Err(view::selection_refusal(&store.root, &workspace, &previous));
            }
            (workspace, previous, store.root.clone())
        };
        if retries(selection) {
            // Without a revised selection, retry the recorded attempt as it is.
            // The request is recorded first, so a repeat after a lost reply
            // returns this attempt instead of starting it again.
            let store = lock(&self.store)?;
            storage::Store::commit_released(store, |state| {
                // Every retry keeps its own alias: a client resending an older
                // request ID after a lost reply finds its attempt only by it.
                state
                    .requests
                    .insert(request.to_owned(), previous.id.clone());
                Ok(())
            })?;
            drop(guard);
            return self.retry_registration(
                &previous.id,
                &previous.generation_id,
                Some(&workspace.id),
            );
        }
        let mut arguments = previous.attach().clone();
        storage::verify(&arguments.project)?;
        git::absent(&root.join("workspaces").join(&workspace.data_id))?;
        if let Some(intent) = &arguments.gate {
            if selection.from.is_some() || selection.repo_from.is_empty() {
                return Err(Error::new(
                    "preparation_arguments",
                    "Gate preparation requires a complete nonempty repo_from selection and excludes from",
                ));
            }
            let selectors = crate::checkout::gate::selectors(&selection.repo_from)?;
            let requested = arguments
                .selection
                .as_ref()
                .map_or(&intent.repo_from, |saved| &saved.requested_revisions);
            if *requested == selectors {
                return Err(Error::new(
                    "preparation_arguments",
                    "selection is unchanged; omit repo_from to retry the recorded selection",
                ));
            }
            let mut revised = crate::checkout::gate::reselect(intent, selectors.clone())?;
            if let Some(saved) = &mut arguments.selection {
                let source = {
                    let store = lock(&self.store)?;
                    crate::checkout::base::source(
                        &store.state,
                        saved.request.source.as_deref(),
                        &saved.request.caller,
                        &arguments.project.path,
                    )?
                };
                let (pins, bases) = crate::checkout::gate::creation_bases(
                    &revised,
                    &source.path,
                    &selectors,
                    &saved.request,
                )?;
                revised.repo_from = pins;
                saved.bases = bases;
                saved.requested_revisions = selectors;
            }
            arguments.gate = Some(revised);
        } else if let Some(intent) = &arguments.git {
            let from = selection
                .from
                .as_deref()
                .filter(|_| selection.repo_from.is_empty())
                .ok_or_else(|| {
                    Error::new(
                        "preparation_arguments",
                        "Git preparation requires from and excludes repo_from",
                    )
                })?;
            if intent.revision_input.as_deref() == Some(from) {
                return Err(Error::new(
                    "preparation_arguments",
                    "selection is unchanged; omit from to retry the recorded selection",
                ));
            }
            arguments.git = Some(if let Some(saved) = &mut arguments.selection {
                let source = {
                    let store = lock(&self.store)?;
                    crate::checkout::base::source(
                        &store.state,
                        saved.request.source.as_deref(),
                        &saved.request.caller,
                        &arguments.project.path,
                    )?
                };
                let mut resolved = None;
                let revised =
                    git::reselect_with(intent, from, workspace.git_directory.as_ref(), || {
                        git::base::require_repository(
                            &git::Git::for_intent(intent),
                            &source.path,
                            &intent.common.path,
                        )?;
                        let base = git::base::resolve(
                            &source.path,
                            &saved.request.base,
                            Some(from),
                            saved.request.no_fetch,
                        )?;
                        let commit = base.commit.clone();
                        resolved = Some(base);
                        Ok(commit)
                    })?;
                saved.bases = [("git".into(), resolved.expect("successful selection"))].into();
                revised
            } else {
                git::reselect(intent, from, workspace.git_directory.as_ref())?
            });
        } else {
            return Err(Error::new(
                "preparation_blocked",
                "borrowed directories cannot be prepared",
            ));
        }
        arguments.continuation = Some(selection.clone());
        let store = lock(&self.store)?;
        if self.stopping.load(Ordering::SeqCst) {
            return Err(Error::new("manager_stopping", "manager is shutting down"));
        }
        if store.state.workspaces[&workspace.id] != workspace
            || store.state.operations[&previous.id] != previous
        {
            return Err(Error::new(
                "stale_operation",
                "workspace preparation changed during provider inspection; inspect again",
            ));
        }
        if store.state.request_known(request) {
            return Err(Error::new(
                "request_conflict",
                "request ID already belongs to another operation",
            ));
        }
        let operation = Operation {
            id: request.to_owned(),
            generation_id: crate::workspaces::model::id()?,
            manager_id: self.manager_id.clone(),
            arguments: Some(arguments),
            phase: Phase::Accepted,
            cancellation_requested: false,
            detail: None,
            message: None,
            failure_context: BTreeMap::default(),
            ..previous
        };
        // The preparation starts only once its attempt is durable.
        storage::Store::commit_released(store, |state| {
            let current = state
                .workspaces
                .get_mut(&workspace.id)
                .expect("selected workspace");
            current.operation_id.clone_from(&operation.id);
            current.state = RuntimeState::Preparing;
            state
                .requests
                .insert(request.to_owned(), operation.id.clone());
            state
                .operations
                .insert(operation.id.clone(), operation.clone());
            Ok(())
        })?;
        drop(guard);
        self.spawn(operation.id.clone(), operation.generation_id.clone());
        self.operation(&operation.id)
    }
}

/// Whether a request retries the recorded selection rather than revising it.
fn retries(selection: &PreparationRequest) -> bool {
    selection.from.is_none() && selection.repo_from.is_empty()
}

pub(crate) fn managed(operation: &Operation) -> bool {
    operation.arguments.as_ref().is_some_and(|arguments| {
        arguments.git.is_some()
            || arguments
                .gate
                .as_ref()
                .is_some_and(|gate| gate.parent.is_some())
    })
}

fn blocked_managed(workspace: &Workspace, operation: &Operation) -> bool {
    matches!(
        operation.phase,
        Phase::Failed | Phase::Cancelled | Phase::RecoveryRequired
    ) && managed(operation)
        && operation.cleanup.is_none()
        && operation.runtime_id.is_none()
        && operation.runtime_command.is_none()
        && workspace.data_receipt.is_none()
        && (super::hooks::retryable(operation)
            || (workspace.git_receipt.is_none() && workspace.gate_receipt.is_none()))
}

/// Whether `workspace prepare` can continue `operation`, with its recorded
/// selection or a revised one.
fn preparable(workspace: &Workspace, operation: &Operation) -> bool {
    workspace.removal.is_none()
        && workspace.operation_id == operation.id
        && blocked_managed(workspace, operation)
        && !super::hooks::interrupted(operation)
}

/// Whether a plain retry, with the recorded selection, can continue `operation`.
pub(crate) fn retryable(workspace: &Workspace, operation: &Operation) -> bool {
    preparable(workspace, operation)
        && operation.phase != Phase::Cancelled
        && !selection_required(operation)
}

/// Whether a revised selection can replace `operation`. An attempt that got as
/// far as its checkout hooks keeps its revision.
pub(crate) fn revisable(workspace: &Workspace, operation: &Operation) -> bool {
    preparable(workspace, operation) && !super::hooks::retryable(operation)
}

/// A repeated request matches what it first asked for: a retry names the
/// attempt it retried, whose generation retries keep; a revision carries
/// its selection as the new attempt's continuation.
fn check_retry(
    operation: &Operation,
    workspace: &str,
    selection: &PreparationRequest,
) -> Result<()> {
    let same = if retries(selection) {
        operation.id == selection.operation && operation.generation_id == selection.generation
    } else {
        operation
            .arguments
            .as_ref()
            .and_then(|args| args.continuation.as_ref())
            == Some(selection)
    };
    if operation.workspace_id == workspace && same {
        Ok(())
    } else {
        Err(Error::new(
            "request_conflict",
            "request ID already has different preparation arguments",
        ))
    }
}

pub(crate) fn superseded(
    state: &crate::workspaces::model::Registry,
    operation: &Operation,
) -> bool {
    operation.cleanup.is_none()
        && operation.runtime_command.is_none()
        && state
            .workspaces
            .get(&operation.workspace_id)
            .is_some_and(|workspace| workspace.operation_id != operation.id)
}

/// Whether the pinned commits hold files that cannot share one checkout. Gate
/// reports the commits only for this conflict; its other composition refusals
/// can be resolved without selecting different ones.
pub(crate) fn commits_conflict(operation: &Operation) -> bool {
    let context = &operation.failure_context;
    context.get("category").and_then(Value::as_str) == Some("composition_conflict")
        && context.get("base_oids").is_some_and(Value::is_object)
}

pub(crate) fn selection_required(operation: &Operation) -> bool {
    commits_conflict(operation)
        || matches!(
            operation
                .failure_context
                .get("category")
                .and_then(Value::as_str),
            Some(
                "remote_branch_unselected"
                    | "worktree_repository_set_mismatch"
                    | "worktree_policy_conflict"
                    | "worktree_policy_missing"
                    | "worktree_policy_invalid"
                    | "revision_unavailable"
                    | "invalid_selector"
            )
        )
}
