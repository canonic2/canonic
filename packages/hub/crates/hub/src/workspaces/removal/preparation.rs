//! Cleanup of accepted preparation evidence without completing checkout creation.

use super::{
    BTreeMap, Engine, Error, Inventory, Item, Operation, Phase, Result, VERSION, Workspace, fs,
    gate, git, lock, storage,
};

impl Engine {
    pub(super) fn prepare_cleanup_storage(&self, workspace: &Workspace) -> Result<()> {
        if workspace.data_receipt.is_some() {
            return Ok(());
        }
        let (root, root_id, operation) = {
            let store = lock(&self.store)?;
            (
                store.root.clone(),
                store.root_id.clone(),
                store.state.operations[&workspace.operation_id].clone(),
            )
        };
        let directory = root.join("workspaces").join(&workspace.data_id);
        let receipt = super::super::engine::provision(
            &root,
            &root_id,
            workspace,
            &operation,
            directory.try_exists()?,
        )?;
        let mut store = lock(&self.store)?;
        store.update(|state| {
            state
                .workspaces
                .get_mut(&workspace.id)
                .expect("workspace")
                .data_receipt = Some(receipt);
            Ok(())
        })
    }

    pub(super) fn preparation_inventory(
        &self,
        workspace: &Workspace,
        discard_changes: bool,
    ) -> Result<Inventory> {
        let operation = lock(&self.store)?.state.operations[&workspace.operation_id].clone();
        let item = if let Some(intent) = &operation.attach().gate {
            let plan = gate::preparation_removal(intent, None, discard_changes)?;
            Item::GatePreparation {
                discard_changes,
                changes: plan.changes,
                digest: plan.digest,
                heads: plan.heads,
            }
        } else {
            let intent = operation.attach().git.as_ref().ok_or_else(|| {
                Error::new(
                    "ownership_ambiguous",
                    "managed preparation intent is missing",
                )
            })?;
            let receipt =
                git::preparation_check(intent, workspace.git_directory.as_ref(), discard_changes)?;
            let head = receipt
                .as_ref()
                .map(|receipt| git::removal_check(intent, receipt))
                .transpose()?;
            if head
                .as_ref()
                .is_some_and(|check| (check.dirty && !discard_changes) || check.locked)
            {
                return Err(Error::new(
                    "checkout_dirty",
                    "prepared Git checkout has changes or a foreign lock; workspace preserved",
                ));
            }
            Item::GitPreparation {
                discard_changes,
                directory: workspace.git_directory.clone(),
                receipt: receipt.clone(),
                head: head.map(|check| check.head),
                changes: if discard_changes {
                    match &receipt {
                        Some(receipt) => Some(git::discard::evidence(intent, receipt)?),
                        None if intent.destination.try_exists()? => {
                            Some(git::discard::directory_evidence(&intent.destination)?)
                        }
                        None => None,
                    }
                } else {
                    None
                },
                present: intent.destination.try_exists()?,
            }
        };
        Ok(Inventory {
            version: VERSION,
            workspace_id: workspace.id.clone(),
            kind: "remove".into(),
            before_remove: None,
            roots: BTreeMap::new(),
            items: vec![item],
        })
    }

    pub(super) fn preparation_effects(
        &self,
        op: &Operation,
        workspace: &Workspace,
        inventory: &Inventory,
    ) -> Result<()> {
        match inventory.items.first() {
            Some(Item::GatePreparation {
                digest,
                discard_changes,
                ..
            }) => {
                let intent =
                    op.attach().gate.as_ref().ok_or_else(|| {
                        Error::new("corrupt_state", "Hub preparation intent missing")
                    })?;
                // A cancellation that arrived after the cleanup started still
                // prevents the deletion it has not begun.
                if self.cleanup_cancelled(&op.id)? {
                    return self.finish_cleanup(op, Phase::Cancelled, None, None, |_| {});
                }
                let plan = match gate::queued(
                    || self.cleanup_cancelled(&op.id),
                    || gate::preparation_removal(intent, Some(digest), *discard_changes),
                ) {
                    // Queued calls end busy only when cancelled.
                    Err(error) if error.code == gate::SOURCE_BUSY => {
                        return self.finish_cleanup(op, Phase::Cancelled, None, None, |_| {});
                    }
                    plan => plan?,
                };
                if !plan.removed {
                    return Err(Error::new(
                        "checkout_ambiguous",
                        "native preparation cleanup did not finish",
                    ));
                }
            }
            Some(Item::GitPreparation {
                directory,
                receipt,
                head,
                changes,
                ..
            }) => {
                let intent =
                    op.attach().git.as_ref().ok_or_else(|| {
                        Error::new("corrupt_state", "Git preparation intent missing")
                    })?;
                if let Some(receipt) = receipt {
                    if !git::removed(intent, receipt)? {
                        let head = head.as_deref().ok_or_else(|| {
                            Error::new("corrupt_state", "prepared checkout HEAD missing")
                        })?;
                        if !self.delete_checkout(
                            op,
                            intent,
                            receipt,
                            head,
                            false,
                            changes.as_ref(),
                        )? {
                            return Ok(());
                        }
                    }
                } else {
                    if git::preparation_check(intent, directory.as_ref(), changes.is_some())?
                        .is_some()
                    {
                        return Err(Error::new(
                            "checkout_changed",
                            "a registration appeared after cleanup confirmation",
                        ));
                    }
                    if intent.destination.try_exists()? {
                        if self.cleanup_cancelled(&op.id)? {
                            return self.finish_cleanup(op, Phase::Cancelled, None, None, |_| {});
                        }
                        let directory = directory.as_ref().ok_or_else(|| {
                            Error::new(
                                "ownership_ambiguous",
                                "destination appeared without a receipt",
                            )
                        })?;
                        storage::verify(directory)?;
                        if let Some(changes) = changes {
                            if git::discard::directory_evidence(&directory.path)? != *changes {
                                return Err(Error::new(
                                    "checkout_changed",
                                    "prepared directory changed after confirmation",
                                ));
                            }
                            fs::remove_dir_all(&directory.path)?;
                        } else {
                            fs::remove_dir(&directory.path)?;
                        }
                    }
                }
            }
            _ => {
                return Err(Error::new(
                    "corrupt_state",
                    "preparation cleanup inventory missing",
                ));
            }
        }
        git::absent(&workspace.checkout.path)?;
        self.finish_checkout_removal(op, false)
    }
}
