//! Workspace coordination: Optional Gate checkout creation and attachment under the workspace lifecycle owner.
//!
//! Hub journals its creation intent before invoking Gate. Reconciliation, or
//! a retry with the recorded selection, reruns Gate's retained worktree command
//! and publishes the receipt, including when native readiness already exists
//! without a runtime receipt.

use crate::checkout::gate::{self, Intent};
use crate::workspaces::engine::{Engine, PreparedContent, lock};
use crate::workspaces::model::{Attach, Binding, Error, Operation, Phase, Result, Workspace};
use crate::workspaces::storage;
use std::{collections::BTreeMap, path::Path};

impl Engine {
    /// Publish identity-preserving repository renames before their live report
    /// disappears. Native I/O stays outside the registry lock.
    pub(crate) fn refresh_gate_receipt(
        &self,
        workspace: &Workspace,
        intent: &Intent,
        discard_changes: bool,
    ) -> Result<gate::Receipt> {
        let previous = workspace
            .gate_receipt
            .as_ref()
            .ok_or_else(|| Error::new("recovery_required", "Gate provider receipt missing"))?;
        let refreshed = gate::refresh_removal(intent, previous, discard_changes)?;
        if refreshed.repositories == previous.repositories {
            return Ok(refreshed);
        }
        let mut store = lock(&self.store)?;
        store.update(|state| {
            let saved = state.workspaces.get_mut(&workspace.id).ok_or_else(|| {
                Error::new(
                    "workspace_changed",
                    "workspace registration changed; inspect again",
                )
            })?;
            if saved.gate_receipt.as_ref() != Some(previous) || saved.removal != workspace.removal {
                return Err(Error::new(
                    "workspace_changed",
                    "Gate receipt changed; inspect again",
                ));
            }
            saved.gate_receipt = Some(refreshed.clone());
            Ok(())
        })?;
        Ok(refreshed)
    }

    #[cfg(test)]
    #[cfg(unix)]
    pub(crate) fn reserve_gate(
        &self,
        name: String,
        project: &Path,
        destination: &Path,
        branch: &str,
        request: &str,
    ) -> Result<(Operation, bool)> {
        self.reserve_gate_from(name, project, destination, branch, &[], request)
    }

    #[cfg(test)]
    #[cfg(unix)]
    pub(crate) fn reserve_gate_from(
        &self,
        name: String,
        project: &Path,
        destination: &Path,
        branch: &str,
        repo_from: &[String],
        request: &str,
    ) -> Result<(Operation, bool)> {
        self.reserve_gate_with_content(
            name,
            project,
            destination,
            branch,
            repo_from,
            request,
            None,
            Vec::new(),
        )
    }

    #[cfg(test)]
    #[cfg(unix)]
    #[expect(
        clippy::too_many_arguments,
        reason = "Combined creation freezes initial context with provider arguments"
    )]
    pub(crate) fn reserve_gate_with_content(
        &self,
        name: String,
        project: &Path,
        destination: &Path,
        branch: &str,
        repo_from: &[String],
        request: &str,
        initial: Option<crate::features::task::initial::Initial>,
        copy: Vec<String>,
    ) -> Result<(Operation, bool)> {
        self.reserve_gate_selected(
            name,
            project,
            destination,
            branch,
            repo_from,
            request,
            initial,
            copy,
            None,
        )
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "Provider inputs and base selection remain separate"
    )]
    pub(crate) fn reserve_gate_selected(
        &self,
        name: String,
        project: &Path,
        destination: &Path,
        branch: &str,
        repo_from: &[String],
        request: &str,
        initial: Option<crate::features::task::initial::Initial>,
        copy: Vec<String>,
        selection: Option<&crate::checkout::base::Request>,
    ) -> Result<(Operation, bool)> {
        let admission = self.workspace_lock(&format!("creation:{request}"))?;
        let _admission = lock(&admission)?;
        if let Some(initial) = &initial {
            initial.document("")?;
        }
        let selectors = gate::selectors(repo_from)?;
        crate::workspaces::model::creation_arguments(&name, request)?;
        crate::checkout::copy_coordination::validate(&copy)?;
        let existing = |store: &storage::Store| -> Result<Option<Operation>> {
            let Some(op) = store.state.requested_operation(request) else {
                return Ok(None);
            };
            // The journaled destination is authoritative: a retry must resolve to
            // exactly it, whatever the recipe or Hub's container now look like.
            if let Some(arguments) = &op.arguments
                && let Some(intent) = &arguments.gate
                && arguments.name == name
                && arguments.initial == initial
                && arguments.copy == copy
                && intent.branch.as_deref() == Some(branch)
                && crate::checkout::base::same_request(arguments.selection.as_ref(), selection)
                && arguments.selection.as_ref().map_or_else(
                    || intent.repo_from == selectors,
                    |s| s.requested_revisions == selectors,
                )
                && storage::binding(project)?.same(&intent.source)
                && intent.destination == gate::destination(&intent.source.path, destination)?.path
            {
                return Ok(Some(op.clone()));
            }
            Err(Error::new(
                "request_conflict",
                "request ID already has different arguments",
            ))
        };
        if let Some(op) = existing(&*lock(&self.store)?)? {
            return Ok((op, false));
        }
        // Hub inspection runs before the registry lock, like Git discovery.
        let mut intent = gate::create_intent(project, destination, branch)?;
        let mut store = lock(&self.store)?;
        if let Some(op) = existing(&store)? {
            return Ok((op, false));
        }
        if let Some(op) = reuse_ready(
            &mut store,
            &intent,
            &name,
            &selectors,
            request,
            initial.as_ref(),
            selection,
        )? {
            return Ok((op, false));
        }
        self.gate_admission(&store, &intent)?;
        drop(store);
        let resolved = self.gate_selection(project, &mut intent, &selectors, selection)?;
        // Content is written before the registry lock; declared first, its
        // cleanup on refusal runs after the guard below is released.
        let prepared = PreparedContent::prepare(self, initial.as_ref())?;
        let mut store = lock(&self.store)?;
        if let Some(op) = existing(&store)? {
            return Ok((op, false));
        }
        if let Some(op) = reuse_ready(
            &mut store,
            &intent,
            &name,
            &selectors,
            request,
            initial.as_ref(),
            selection,
        )? {
            return Ok((op, false));
        }
        self.gate_admission(&store, &intent)?;
        let parent = intent.parent.clone().expect("creation parent");
        let arguments = Attach {
            selection: resolved,
            continuation: None,
            initial,
            name,
            project: intent.source.clone(),
            // A reservation until Hub's readiness receipt binds the checkout root.
            checkout: Binding {
                path: intent.destination.clone(),
                identity: parent.identity,
            },
            git: None,
            gate: Some(intent),
            copy,
        };
        for old in store.state.projects.values() {
            crate::workspaces::engine::same_location(&old.source, &arguments.project)?;
        }
        self.register(&mut store, &arguments, request, prepared.as_ref())
    }

    fn gate_selection(
        &self,
        project: &Path,
        intent: &mut Intent,
        selectors: &BTreeMap<String, String>,
        selection: Option<&crate::checkout::base::Request>,
    ) -> Result<Option<crate::checkout::base::Selection>> {
        let Some(inputs) = selection else {
            intent.repo_from.clone_from(selectors);
            return Ok(None);
        };
        let (source, copy_source) = {
            let store = lock(&self.store)?;
            (
                crate::checkout::base::source(
                    &store.state,
                    inputs.source.as_deref(),
                    &inputs.caller,
                    project,
                )?,
                crate::checkout::base::source(
                    &store.state,
                    inputs.copy_selector(),
                    project,
                    project,
                )?,
            )
        };
        let (pins, bases) = gate::creation_bases(intent, &source.path, selectors, inputs)?;
        intent.repo_from = pins;
        Ok(Some(crate::checkout::base::Selection {
            request: inputs.clone(),
            requested_revisions: selectors.clone(),
            bases,
            copy_source,
        }))
    }

    /// Check Hub registry admission before accepting native worktree creation.
    fn gate_admission(&self, store: &storage::Store, intent: &Intent) -> Result<()> {
        if self.stopping.load(std::sync::atomic::Ordering::SeqCst) {
            return Err(Error::new("manager_stopping", "manager is shutting down"));
        }
        for candidate in [&intent.source.path, &intent.destination] {
            if crate::workspaces::project::overlaps_state(&store.root, candidate) {
                return Err(Error::new(
                    "path_overlap",
                    "source and destination must be outside the project's .hub/local",
                ));
            }
        }
        if let Some(workspace) = store.state.workspaces.values().find(|workspace| {
            workspace.removal.is_none() && workspace.checkout.path == intent.destination
        }) {
            let registration = store.state.operations.get(&workspace.operation_id);
            // A recorded source choice must be usable before suggesting retry.
            let retry = registration
                .filter(|operation| crate::checkout::preparation::retryable(workspace, operation))
                .map(|_| {
                    crate::checkout::preparation::view::retry_command(&store.root, &workspace.id)
                });
            // Only an unfinished preparation is offered for abandonment: removing
            // a ready workspace would delete working checkout, branches and data.
            let abandon = registration
                .is_some_and(|operation| operation.phase != Phase::Succeeded)
                .then(|| {
                    crate::workspaces::project::command(
                        &store.root,
                        &format!("workspace remove -w {}", workspace.id),
                    )
                });
            let message = match (&retry, &abandon) {
                (Some(retry), Some(abandon)) => format!(
                    "destination already reserved by workspace {}; after resolving its failure, run {retry}, or abandon it with {abandon}",
                    workspace.id
                ),
                (_, Some(abandon)) => format!(
                    "destination already reserved by workspace {}; abandon its preparation with {abandon}, which previews what it deletes",
                    workspace.id
                ),
                _ => format!(
                    "destination already used by workspace {}; choose another destination",
                    workspace.id
                ),
            };
            let mut error = Error::new("checkout_bound", message);
            error
                .context
                .insert("category".into(), serde_json::json!("resource_conflict"));
            error
                .context
                .insert("workspace_id".into(), serde_json::json!(workspace.id));
            if let Some(retry) = retry {
                error
                    .context
                    .insert("retry_command".into(), serde_json::json!(retry));
            }
            return Err(error);
        }
        // A removed workspace's confirmed cleanup keeps its path until it settles.
        crate::workspaces::removal::ensure_checkout_available(&store.state, &intent.destination)
    }

    pub(crate) fn prepare_gate(
        &self,
        operation: &Operation,
        workspace: &mut Workspace,
        intent: &Intent,
    ) -> Result<()> {
        if let Some(receipt) = &workspace.gate_receipt {
            return gate::inspect(intent, receipt);
        }
        if let Some(parent) = &intent.parent {
            storage::verify(parent)?;
        }
        let receipt = gate::prepare(intent)?;
        // Before the checkpoint, as for Git: later resumes leave upstreams alone.
        if let Some(selection) = &operation.attach().selection {
            gate::track_upstreams(&receipt, &selection.bases)?;
        }
        let mut store = lock(&self.store)?;
        store.update(|state| {
            let current = &state.operations[&operation.id];
            if current.generation_id != operation.generation_id
                || current.phase != Phase::EffectPending
            {
                return Err(Error::new(
                    "stale_generation",
                    "Hub checkpoint no longer owns the operation",
                ));
            }
            let saved = state
                .workspaces
                .get_mut(&operation.workspace_id)
                .expect("workspace owner");
            saved.checkout = receipt.location.clone();
            saved.gate_receipt = Some(receipt.clone());
            Ok(())
        })?;
        workspace.checkout = receipt.location.clone();
        workspace.gate_receipt = Some(receipt);
        Ok(())
    }
}

fn reuse_ready(
    store: &mut storage::Store,
    intent: &Intent,
    name: &str,
    selectors: &std::collections::BTreeMap<String, String>,
    request: &str,
    initial: Option<&crate::features::task::initial::Initial>,
    selection: Option<&crate::checkout::base::Request>,
) -> Result<Option<Operation>> {
    let ready = store.state.workspaces.values().find_map(|workspace| {
        if workspace.removal.is_some()
            || workspace.name != name
            || workspace.checkout.path != intent.destination
        {
            return None;
        }
        let operation = &store.state.operations[&workspace.operation_id];
        let arguments = operation.attach();
        let original = arguments.gate.as_ref()?;
        (workspace.gate_receipt.is_some()
            && operation.phase == Phase::Succeeded
            && original.source.same(&intent.source)
            && original.branch == intent.branch
            && crate::checkout::base::same_request(arguments.selection.as_ref(), selection)
            && arguments
                .selection
                .as_ref()
                .map_or(&original.repo_from, |saved| &saved.requested_revisions)
                == selectors)
            .then_some((workspace, operation))
    });
    let Some((workspace, operation)) = ready else {
        return Ok(None);
    };
    if operation.attach().initial.as_ref() != initial {
        return Err(Error::new(
            "request_conflict",
            "workspace exists with different initial content; update it explicitly",
        ));
    }
    storage::verify(&workspace.checkout)?;
    let operation = operation.clone();
    store.update(|state| {
        state.requests.insert(request.into(), operation.id.clone());
        Ok(())
    })?;
    Ok(Some(operation))
}

#[cfg(test)]
#[cfg(unix)]
mod tests;
