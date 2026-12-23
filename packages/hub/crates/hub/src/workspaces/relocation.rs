//! Follows an attached checkout that was moved, for example with
//! `git worktree move`, when it is attached again from its new path.

use super::engine::{Engine, creates_gate_workspace, lock, provider_name, same_location};
use super::model::{Error, Operation, Phase, Registry, Result, Workspace};
use super::{project, removal, storage};
use crate::checkout::gate::{self, Intent};
use crate::features::task::initial::Initial;
use serde_json::json;
use std::path::Path;

/// An attachment request, before its paths are resolved.
pub(crate) struct Request<'a> {
    pub(crate) name: &'a str,
    pub(crate) project: &'a Path,
    pub(crate) checkout: &'a Path,
    pub(crate) id: &'a str,
    pub(crate) gate: Option<&'a Intent>,
    pub(crate) initial: Option<&'a Initial>,
}

impl Engine {
    /// Points the workspace that `request`'s checkout is linked to at the
    /// checkout's new path. Returns `None` when the checkout is not linked to
    /// another path's workspace here, so it is an ordinary attachment.
    pub(crate) fn attach_moved(&self, request: &Request) -> Result<Option<Operation>> {
        let checkout = storage::binding(request.checkout)?;
        let Some((project_id, workspace_id)) = project::link_owner(&checkout.path)? else {
            return Ok(None);
        };
        let moved = |state: &Registry| {
            state
                .workspaces
                .get(&workspace_id)
                .filter(|workspace| {
                    workspace.removal.is_none() && workspace.checkout.path != checkout.path
                })
                .cloned()
        };
        {
            let store = lock(&self.store)?;
            if store.root_id != project_id
                || store.state.requested_operation(request.id).is_some()
                || moved(&store.state).is_none()
            {
                return Ok(None);
            }
        }
        let mutex = self.workspace_lock(&workspace_id)?;
        let _guard = mutex
            .try_lock()
            .map_err(|_| Error::new("operation_busy", "workspace mutation is in progress"))?;
        // Gate inspects the checkout at its new path before any registry lock.
        let receipt = request.gate.map(gate::prepare).transpose()?;
        let mut store = lock(&self.store)?;
        store.state.refuse_retained_request(request.id)?;
        let Some(workspace) = moved(&store.state) else {
            return Ok(None);
        };
        let project = storage::binding(request.project)?;
        project::ensure_registrable(&store.root, &project, &checkout)?;
        removal::ensure_checkout_available(&store.state, &checkout.path)?;
        for other in store.state.workspaces.values() {
            if other.removal.is_none() && other.id != workspace.id {
                same_location(&other.checkout, &checkout)?;
                if other.checkout.same(&checkout) {
                    return Err(Error::new(
                        "checkout_bound",
                        "checkout is already bound to another workspace",
                    ));
                }
            }
        }
        admissible(&store.state, &workspace, request)?;
        // Written before the registry: the link names the same workspace either
        // way, and a failed commit leaves the attachment to be repeated.
        if store.root.ends_with(project::STATE) {
            let location = project::Location::at(project::root_of(&store.root).to_owned());
            project::link(&checkout.path, &location, &project_id, &workspace.id)?;
        }
        store.update(|state| {
            let operation = state
                .operations
                .get_mut(&workspace.operation_id)
                .expect("workspace operation");
            let arguments = operation
                .arguments
                .as_mut()
                .expect("registration arguments");
            arguments.checkout = checkout.clone();
            arguments.gate = request.gate.cloned();
            let operation = operation.clone();
            let saved = state
                .workspaces
                .get_mut(&workspace.id)
                .expect("moved workspace");
            saved.checkout = checkout.clone();
            saved.gate_receipt = receipt;
            state
                .requests
                .insert(request.id.to_owned(), operation.id.clone());
            Ok(Some(operation))
        })
    }
}

/// Whether `workspace` can follow its moved checkout as `request` asks.
fn admissible(state: &Registry, workspace: &Workspace, request: &Request) -> Result<()> {
    let old = workspace.checkout.path.display();
    let refuse = |code: &str, message: String| {
        let mut error = Error::new(code, message);
        error
            .context
            .insert("workspace_id".into(), json!(workspace.id));
        error
            .context
            .insert("workspace".into(), json!(workspace.name));
        error
            .context
            .insert("saved_checkout".into(), json!(workspace.checkout.path));
        Err(error)
    };
    // Only a verified absence shows a move; a copy leaves the original there.
    if !workspace
        .checkout
        .path
        .symlink_metadata()
        .is_err_and(|error| error.kind() == std::io::ErrorKind::NotFound)
    {
        return refuse(
            "checkout_bound",
            format!(
                "this checkout is linked to workspace {}, whose own checkout is still at {old}. If this folder is a copy, delete its .hub/local/workspace.json before attaching it",
                workspace.name
            ),
        );
    }
    let operation = &state.operations[&workspace.operation_id];
    let arguments = operation.attach();
    if arguments.git.is_some() || creates_gate_workspace(arguments) {
        return refuse(
            "checkout_moved",
            format!(
                "Hub created this checkout for workspace {} at {old}, and its saved path cannot change. Move it back there, with git worktree move for a Git worktree",
                workspace.name
            ),
        );
    }
    if workspace.name != request.name {
        return refuse(
            "checkout_moved",
            format!(
                "this checkout belongs to workspace {}, which was attached at {old}. Attach it as {} to update that workspace's saved path",
                workspace.name, workspace.name
            ),
        );
    }
    let provider = if request.gate.is_some() {
        "gate"
    } else {
        "directory"
    };
    if provider_name(arguments) != provider {
        return refuse(
            "checkout_moved",
            format!(
                "workspace {} was attached with provider {}. Use the same provider to update its saved path",
                workspace.name,
                provider_name(arguments)
            ),
        );
    }
    if operation.phase != Phase::Succeeded
        || removal::pending_cleanup(state, &workspace.id, None)
        || !removal::running_work(state, &workspace.id).is_empty()
    {
        return refuse(
            "runtime_active",
            format!(
                "workspace {} has unfinished work or cleanup. Stop or finish it, then attach the moved checkout again",
                workspace.name
            ),
        );
    }
    if request.initial.is_some() && request.initial != arguments.initial.as_ref() {
        return refuse(
            "request_conflict",
            format!(
                "workspace {} already has task content. Attach the moved checkout without initial content, then use hub workspace update",
                workspace.name
            ),
        );
    }
    Ok(())
}
