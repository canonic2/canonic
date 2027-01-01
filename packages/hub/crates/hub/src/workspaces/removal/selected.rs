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
        retained.push(
            "borrowed checkout and branches (Hub registered this folder but did not create it)",
        );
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
    let mut summary = json!({"workspace_id":workspace.id,"name":workspace.name,"address":address,"kind":"cleanup",
        "digest":digest,"confirmation_required":true,"selection":selection,"targets":targets,
        "retained":retained,"data_root":root.join("workspaces").join(&workspace.data_id)});
    // Keeping the checkout is the caller's choice, not something to finish.
    if *borrowed
        && selection.worktree
        && let Some(action) = gate_removal(workspace, selection.branches)
    {
        summary["next_actions"] = json!([action]);
    }
    Some(summary)
}

/// Gate's own reviewed removal of an attached linked Gate worktree. Attaching
/// gave Hub no authority to delete it; Gate checks that it created this exact
/// worktree, protects uncommitted work and asks for its own confirmation.
fn gate_removal(workspace: &Workspace, branches: bool) -> Option<Value> {
    let receipt = workspace.gate_receipt.as_ref()?;
    let checkout = &receipt.location.path;
    if *checkout == receipt.source || !checkout.exists() {
        return None;
    }
    let quoted = |path: &Path| crate::interface::output::shell_quote(&path.to_string_lossy());
    let flag = if branches { " --remove-branch" } else { "" };
    Some(json!({
        "server":"gate","tool":"worktree_remove_preview",
        "arguments":{"project":receipt.source,"path":checkout,"remove_branch":branches},
        "command":format!("gate worktree remove {} --project {}{flag}", quoted(checkout), quoted(&receipt.source)),
        "prerequisites":"Only when the checkout is no longer needed: finish this removal first, then review Gate's preview and call worktree_remove with the same arguments for ordinary confirmation."
    }))
}

/// Whether a removed workspace still holds anything this inventory would delete.
fn nothing_left(inventory: &Inventory) -> bool {
    let Some(Item::Selected {
        checkout,
        data,
        branches,
        ..
    }) = inventory.items.first()
    else {
        return false;
    };
    let data_left = data.as_ref().is_some_and(|data| {
        data.items
            .iter()
            .any(|item| !matches!(item, Item::Volume { present: false, .. }))
    });
    checkout.is_none() && !data_left && branches.iter().all(|branch| branch.kept().is_some())
}

/// Lists the workspace's branches that the branch checks kept, each with its
/// reason, in a removal's result. The user's own branches are not listed. An
/// unmerged branch of a Gate checkout gets Gate's branch-removal review, which
/// can delete it once the user chooses to.
fn kept_branches(
    result: &mut Value,
    workspace: &Workspace,
    kept: &[(&git::branches::Target, &str)],
) {
    let kept: Vec<_> = kept
        .iter()
        .filter(|(_, reason)| !reason.starts_with("branch_preexisting"))
        .collect();
    if kept.is_empty() {
        return;
    }
    result["kept_branches"] = json!(
        kept.iter()
            .map(|(branch, reason)| {
                let mut view = branch.view();
                view["retained_reason"] = json!(reason);
                view
            })
            .collect::<Vec<_>>()
    );
    let gate = workspace.gate_receipt.as_ref();
    let mut actions = Vec::new();
    for (branch, reason) in &kept {
        if !reason.starts_with("branch_unmerged") {
            continue;
        }
        // Gate's report names each repository's entry in the source checkout.
        let repository = gate.and_then(|receipt| {
            receipt.report["repository_details"]
                .as_object()?
                .iter()
                .find(|(_, details)| {
                    details["source_entry"]
                        .as_str()
                        .and_then(|entry| Path::new(entry).canonicalize().ok())
                        .is_some_and(|entry| {
                            branch
                                .repository()
                                .canonicalize()
                                .is_ok_and(|ours| ours == entry)
                        })
                })
                .map(|(id, _)| id.clone())
        });
        if let (Some(receipt), Some(repository)) = (gate, repository) {
            actions.push(json!({
                "server":"gate","tool":"branch_remove_preview",
                "arguments":{"project":receipt.source,"repo":repository,"branches":[branch.branch()],"force":true},
                "prerequisites":"Hub could not confirm this branch's commits are integrated. Review Gate's inventory; only if the commits are no longer needed, call branch_remove with the same arguments for ordinary confirmation."
            }));
        }
    }
    if !actions.is_empty() {
        let mut existing = result["next_actions"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        existing.extend(actions);
        result["next_actions"] = json!(existing);
    }
}

impl Engine {
    /// Names, in a finished removal's view, the branches its checks kept, from
    /// the confirmed inventory while the workspace record still holds it.
    pub(crate) fn report_kept_branches(&self, view: &mut Value) {
        if view.get("kept_branches").is_some()
            || view["operation"]["cleanup"]["kind"] != "cleanup"
            || view["operation"]["phase"] != "succeeded"
        {
            return;
        }
        let Some(results) = view["operation"]["cleanup"]["results"].as_object() else {
            return;
        };
        let reasons: Vec<(usize, String)> = results
            .iter()
            .filter_map(|(key, outcome)| {
                let index = key.strip_prefix("branch/")?.parse().ok()?;
                Some((index, outcome["kept"].as_str()?.to_owned()))
            })
            .collect();
        if reasons.is_empty() {
            return;
        }
        let version = self.version();
        let Some((op, workspace)) = view["operation"]["id"]
            .as_str()
            .and_then(|id| version.state.operations.get(id))
            .and_then(|op| Some((op, version.state.workspaces.get(&op.workspace_id)?)))
        else {
            return;
        };
        let Some(Ok(inventory)) = op
            .cleanup
            .as_ref()
            .map(|cleanup| super::read_inventory(cleanup, workspace))
        else {
            return;
        };
        let Some(Item::Selected { branches, .. }) = inventory.items.first() else {
            return;
        };
        let kept: Vec<_> = reasons
            .iter()
            .filter_map(|(index, reason)| Some((branches.get(*index)?, reason.as_str())))
            .collect();
        kept_branches(view, workspace, &kept);
    }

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
        // A retried request whose removal forgot the workspace gets that removal.
        if confirm.is_some()
            && let Some(forget) = super::forgotten(self, request)?
            && let Some(view) = forget.view.filter(|_| forget.done)
        {
            if &forget.selection != selection {
                return Err(Error::new(
                    "request_conflict",
                    "request ID already has different arguments",
                ));
            }
            return Ok(view);
        }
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
                return Err(store.state.selection_refusal(selector));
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
        // Branches the checks still keep are listed with how to delete them.
        if let Some(removed) = &workspace.removal
            && !selection.history
            && confirm.is_none()
        {
            let inventory = self.selected_inventory(&workspace, selection)?;
            if let Some(Item::Selected { branches, .. }) = inventory.items.first()
                && nothing_left(&inventory)
            {
                let mut result = self.operation(&removed.operation_id)?;
                // Today's checks, not the earlier removal's, say why each stays.
                let kept: Vec<_> = branches
                    .iter()
                    .filter_map(|branch| Some((branch, branch.kept()?)))
                    .collect();
                if let Some(view) = result.as_object_mut() {
                    view.remove("kept_branches");
                    view.remove("next_actions");
                }
                kept_branches(&mut result, &workspace, &kept);
                return Ok(result);
            }
        }
        self.admit(&workspace, &input)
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
            task_unreadable: false,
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
            return git::branches::Target::plan(
                &intent.source.path,
                &git::Git::for_intent(intent),
                true,
                &receipt.branch,
                removing,
                intent.new_branch,
                (!deleted).then_some(workspace.checkout.path.as_path()),
            );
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
        self.retire_command_history(op, workspace, data.is_some())
    }

    /// Finished command history leaves the registry with its workspace. It is
    /// deleted with the data it shares generation folders with, once the
    /// removal completed without failures; otherwise it is kept as history,
    /// whose volume receipts a repeated removal reads.
    fn retire_command_history(
        &self,
        op: &Operation,
        workspace: &Workspace,
        data: bool,
    ) -> Result<()> {
        let folders = {
            let mut store = lock(&self.store)?;
            let saved = &store.state.operations[&op.id];
            if saved.phase != Phase::Succeeded {
                return Ok(());
            }
            let delete = data && saved.detail.is_none();
            super::retention::commit_removed(&mut store, &workspace.id, delete)?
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
