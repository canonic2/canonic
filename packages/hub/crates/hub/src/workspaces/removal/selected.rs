//! Selection planning and ordered effects for one digest-confirmed workspace removal.

use super::super::model::CleanupSelection;
use super::{
    Arc, BTreeMap, Engine, Error, Inventory, Item, Operation, Outcome, Phase, Request, Result,
    Tombstone, VERSION, Value, Workspace, git, lock, now, storage,
};
use serde_json::json;
use std::path::Path;

/// Compose the selected components without exposing private inventory receipts.
pub(super) fn summary(
    inventory: &Inventory,
    digest: &str,
    workspace: &Workspace,
    address: &str,
    root: &Path,
) -> Option<Value> {
    let Item::Selected {
        borrowed,
        selection,
        checkout,
        data,
        branches,
    } = inventory.items.first()?
    else {
        return None;
    };
    let mut targets = serde_json::Map::new();
    for component in [checkout, data].into_iter().flatten() {
        let component = super::summary(component, "", workspace, address, root);
        targets.extend(
            component["targets"]
                .as_object()
                .cloned()
                .unwrap_or_default(),
        );
    }
    targets.insert(
        "branches".into(),
        json!(
            branches
                .iter()
                .map(git::branches::Target::view)
                .collect::<Vec<_>>()
        ),
    );
    if selection.history {
        targets.insert("history".into(), json!({"delete":true}));
    }
    let mut retained = Vec::new();
    if !selection.worktree {
        retained.push("checkout");
    }
    if *borrowed {
        retained.push("borrowed checkout and branches");
    }
    if !selection.branches {
        retained.push("branches");
    }
    if !selection.data {
        retained.push("data and volumes");
    }
    if !selection.history {
        retained.push("workspace record and history");
    }
    Some(
        json!({"workspace_id":workspace.id,"name":workspace.name,"address":address,"kind":"cleanup",
        "digest":digest,"confirmation_required":true,"selection":selection,"targets":targets,
        "retained":retained,"data_root":root.join("workspaces").join(&workspace.data_id)}),
    )
}

impl Engine {
    fn cleanup_checkout_available(&self, workspace: &Workspace) -> Result<()> {
        let store = lock(&self.store)?;
        if store.state.workspaces.values().any(|other| {
            other.id != workspace.id
                && other.removal.is_none()
                && other.checkout.path == workspace.checkout.path
        }) {
            return Err(Error::new(
                "checkout_bound",
                "checkout belongs to another workspace; remove that workspace before deleting its checkout",
            ));
        }
        Ok(())
    }

    pub(super) fn owns_checkout(&self, workspace: &Workspace) -> Result<bool> {
        let store = lock(&self.store)?;
        let arguments = store.state.operations[&workspace.operation_id].attach();
        Ok(arguments.git.is_some()
            || arguments
                .gate
                .as_ref()
                .is_some_and(|intent| intent.branch.is_some()))
    }

    pub(in crate::workspaces) fn cleanup_selected(
        self: &Arc<Self>,
        selector: &str,
        selection: &CleanupSelection,
        confirm: Option<&str>,
        request: &str,
    ) -> Result<Value> {
        if selection.discard_changes && !selection.worktree {
            return Err(Error::new(
                "invocation",
                "--discard-changes conflicts with --keep checkout",
            ));
        }
        if selection.is_empty() {
            return Err(Error::new(
                "cleanup_selection",
                "this removal deletes nothing; remove the workspace without --confirm",
            ));
        }
        super::super::closure::removal_request(
            &lock(&self.store)?.state,
            request,
            selector,
            false,
            Some(selection),
            selection.discard_changes,
            confirm,
        )?;
        // Cleanup never silently chooses a new workspace over a retired workspace with the same name.
        let workspace = {
            let store = lock(&self.store)?;
            let workspaces: Vec<_> = store
                .state
                .workspaces
                .values()
                .filter(|workspace| store.state.selects(workspace, selector))
                .collect();
            let [workspace] = workspaces.as_slice() else {
                return Err(Error::new(
                    "workspace_selection",
                    "select one workspace; use its exact ID from hub workspace list for reused names",
                ));
            };
            (*workspace).clone()
        };
        if selection.discard_changes && !self.owns_checkout(&workspace)? {
            return Err(Error::new(
                "checkout_borrowed",
                "discard requires an owned managed checkout",
            ));
        }
        let deleted = workspace
            .removal
            .as_ref()
            .is_some_and(|r| r.checkout == "deleted");
        let input = Request {
            selector,
            kind: "cleanup",
            delete_checkout: deleted || (selection.worktree && self.owns_checkout(&workspace)?),
            discard_changes: selection.discard_changes,
            confirm,
            id: request,
            selection: Some(selection.clone()),
        };
        if let Some(operation) = self.cleanup_retry(&input)? {
            return self.operation(&operation);
        }
        if let Some(result) = self.join_removal(&workspace, confirm, Some(selection))? {
            return Ok(result);
        }
        // Removing a removed workspace again deletes what it kept; with nothing
        // left, the earlier removal is the answer and no new operation starts.
        if let Some(removed) = &workspace.removal
            && !selection.history
            && confirm.is_none()
            && self.nothing_left(&workspace, selection)?
        {
            return self.operation(&removed.operation_id);
        }
        self.admit(&workspace, &input)
    }

    /// Whether a removed workspace still holds anything this selection would delete.
    fn nothing_left(&self, workspace: &Workspace, selection: &CleanupSelection) -> Result<bool> {
        let inventory = self.selected_inventory(workspace, selection)?;
        let Some(Item::Selected {
            checkout,
            data,
            branches,
            ..
        }) = inventory.items.first()
        else {
            return Ok(false);
        };
        let data_left = data.as_ref().is_some_and(|data| {
            data.items
                .iter()
                .any(|item| !matches!(item, Item::Volume { present: false, .. }))
        });
        Ok(checkout.is_none()
            && !data_left
            && branches.iter().all(|branch| branch.kept().is_some()))
    }

    pub(super) fn selected_inventory(
        &self,
        workspace: &Workspace,
        selection: &CleanupSelection,
    ) -> Result<Inventory> {
        let managed = self.owns_checkout(workspace)?;
        let deleted = workspace
            .removal
            .as_ref()
            .is_some_and(|r| r.checkout == "deleted");
        let checkout = if selection.worktree && managed && !deleted {
            self.cleanup_checkout_available(workspace)?;
            Some(Box::new(
                self.checkout_inventory(workspace, selection.discard_changes)?,
            ))
        } else {
            None
        };
        let data = selection
            .data
            .then(|| self.removal_data_inventory(workspace).map(Box::new))
            .transpose()?;
        if selection.history {
            if managed && checkout.is_none() {
                self.forget_checkout_check(workspace)?;
            }
            if !selection.data
                && self
                    .reset_inventory(workspace)?
                    .items
                    .iter()
                    .any(|item| !matches!(item, Item::Volume { present: false, .. }))
            {
                return Err(Error::new(
                    "data_retained",
                    "forgetting needs the workspace data deleted; drop --keep data",
                ));
            }
            if let Some(path) = self.unlisted_temporary(workspace)? {
                return Err(Error::new(
                    "data_retained",
                    format!(
                        "inspect retained temporary files at {} before forgetting history",
                        path.display()
                    ),
                ));
            }
        }
        let branches = if selection.branches {
            self.branch_inventory(workspace, checkout.is_some())?
        } else {
            Vec::new()
        };
        Ok(Inventory {
            version: VERSION,
            workspace_id: workspace.id.clone(),
            kind: "cleanup".into(),
            before_remove: None,
            roots: BTreeMap::new(),
            items: vec![Item::Selected {
                borrowed: !managed,
                selection: selection.clone(),
                checkout,
                data,
                branches,
            }],
        })
    }

    fn branch_inventory(
        &self,
        workspace: &Workspace,
        removing: bool,
    ) -> Result<Vec<git::branches::Target>> {
        let registration = lock(&self.store)?.state.operations[&workspace.operation_id].clone();
        let removing = removing.then_some(workspace.checkout.path.as_path());
        let deleted = workspace
            .removal
            .as_ref()
            .is_some_and(|removal| removal.checkout == "deleted");
        if let (Some(intent), Some(receipt)) = (&registration.attach().git, &workspace.git_receipt)
        {
            storage::verify(&intent.source)?;
            return Ok(vec![git::branches::Target::plan(
                &intent.source.path,
                &git::process::Git::for_intent(intent),
                true,
                &receipt.branch,
                removing,
                intent.new_branch,
                (!deleted).then_some(workspace.checkout.path.as_path()),
            )?]);
        }
        if let (Some(intent), Some(receipt)) =
            (&registration.attach().gate, &workspace.gate_receipt)
        {
            if intent.branch.is_none() {
                return Ok(Vec::new());
            }
            storage::verify(&intent.source)?;
            return crate::checkout::gate::branch_targets(receipt, removing.is_some(), deleted);
        }
        // A finished managed checkout without a receipt is inconsistent, but an
        // unfinished preparation is abandoned without one: no receipt proves
        // that a branch is Hub's, so none is listed. Gate's preparation cleanup
        // removes what Gate created; a branch Git created before failing stays.
        if registration.phase == Phase::Succeeded
            && matches!(workspace.provider.as_str(), "git" | "gate")
        {
            return Err(Error::new(
                "branch_unreceipted",
                "finish or reconcile checkout preparation before selecting branch cleanup",
            ));
        }
        // Attached directories and their branches belong to their user.
        Ok(Vec::new())
    }

    pub(super) fn selected_effects(
        &self,
        op: &Operation,
        workspace: &Workspace,
        inventory: &Inventory,
    ) -> Result<()> {
        let Some(Item::Selected {
            checkout,
            data,
            branches,
            ..
        }) = inventory.items.first()
        else {
            return Err(Error::new(
                "corrupt_state",
                "selected cleanup inventory missing",
            ));
        };
        if let Some(checkout) = checkout {
            self.cleanup_checkout_available(workspace)?;
            self.checkout_effects(op, workspace, checkout)?;
            let completed = {
                let store = lock(&self.store)?;
                let saved = &store.state.operations[&op.id];
                saved.phase == Phase::EffectPending
                    && saved
                        .cleanup
                        .as_ref()
                        .is_some_and(|cleanup| cleanup.results.contains_key("checkout"))
            };
            if !completed {
                return Ok(());
            }
            if self.crash_point("cleanup_after_checkout") {
                return Ok(());
            }
        }
        for (index, branch) in branches.iter().enumerate() {
            if self.cleanup_cancelled(&op.id)? {
                break;
            }
            // A branch planned as kept (the user's own, unmerged or in use) is
            // the plan, not a partial removal.
            let outcome = if let Some(reason) = branch.kept() {
                Outcome {
                    kept: Some(reason.into()),
                    ..Outcome::default()
                }
            } else {
                match branch.remove() {
                    Ok(deleted) => Outcome {
                        deleted: u64::from(deleted),
                        absent: u64::from(!deleted),
                        ..Outcome::default()
                    },
                    Err(error) => Outcome {
                        failed: vec![format!("{}: {}", error.code, error.message)],
                        ..Outcome::default()
                    },
                }
            };
            self.record_results(
                op,
                &BTreeMap::from([(format!("branch/{index}"), outcome)]),
                None,
            )?;
        }
        if let Some(data) = data {
            if !self.reset_effects(op, data)? {
                return Ok(());
            }
            if lock(&self.store)?.state.operations[&op.id].phase != Phase::EffectPending {
                return Ok(());
            }
        }
        self.finish_selected(op, workspace)?;
        if data.is_some() {
            self.retire_command_history(op, workspace)?;
        }
        Ok(())
    }

    /// Finished command history goes with the data it shares generation folders
    /// with, once the removal completed without failures.
    fn retire_command_history(&self, op: &Operation, workspace: &Workspace) -> Result<()> {
        let folders = {
            let mut store = lock(&self.store)?;
            let saved = &store.state.operations[&op.id];
            if saved.phase != Phase::Succeeded || saved.detail.is_some() {
                return Ok(());
            }
            super::retention::commit_all(&mut store, &workspace.id)?
        };
        super::retention::delete_folders(&folders);
        Ok(())
    }

    pub(super) fn finish_selected(&self, op: &Operation, workspace: &Workspace) -> Result<()> {
        let results = lock(&self.store)?.state.operations[&op.id]
            .cleanup
            .as_ref()
            .expect("cleanup")
            .results
            .clone();
        let partial = results.values().any(|outcome| !outcome.failed.is_empty());
        let cancelled = self.cleanup_cancelled(&op.id)?;
        // Kept preexisting branches record empty outcomes; they are not effects.
        let untouched = results
            .values()
            .all(|o| o.deleted + o.absent == 0 && o.failed.is_empty());
        if cancelled && untouched {
            return self.finish_cleanup(op, Phase::Cancelled, None, Some(results), |_| {});
        }
        let deleted = workspace
            .removal
            .as_ref()
            .is_some_and(|r| r.checkout == "deleted")
            || results
                .get("checkout")
                .is_some_and(|o| o.deleted + o.absent > 0 && o.failed.is_empty());
        let mut saved = op.clone();
        saved.cleanup.as_mut().expect("cleanup").delete_checkout = deleted;
        // A completed coordinator can retain individual resources. Its results and
        // CLI exit status distinguish partial cleanup from complete cleanup.
        self.finish_cleanup(
            &saved,
            Phase::Succeeded,
            if cancelled {
                Some("cleanup_cancelled")
            } else {
                partial.then_some("cleanup_partial")
            },
            Some(results),
            |workspace| {
                workspace.removal = Some(Tombstone {
                    operation_id: op.id.clone(),
                    removed_at: now(),
                    checkout: if deleted { "deleted" } else { "retained" }.into(),
                });
            },
        )
    }
}
