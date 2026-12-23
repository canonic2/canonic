//! Workspace coordination: Git preparation coordinated exclusively by the workspace lifecycle owner.

use crate::checkout::git;
use crate::checkout::git::Intent;
use crate::workspaces::engine::{Engine, PreparedContent, lock};
use crate::workspaces::model::{Attach, Binding, Error, Operation, Phase, Result, Workspace};
use crate::workspaces::storage;
use std::path::Path;
#[cfg(test)]
#[cfg(unix)]
mod tests;

impl Engine {
    #[cfg(test)]
    #[cfg(unix)]
    #[expect(
        clippy::too_many_arguments,
        reason = "Explicit creation request matches the CLI/protocol contract"
    )]
    pub(crate) fn reserve_git(
        &self,
        name: String,
        project: &Path,
        destination: &Path,
        branch: &str,
        new_branch: bool,
        revision: Option<&str>,
        request: &str,
    ) -> Result<(Operation, bool)> {
        self.reserve_git_with_content(
            name,
            project,
            destination,
            branch,
            new_branch,
            revision,
            request,
            None,
            Vec::new(),
        )
    }

    #[cfg(test)]
    #[cfg(unix)]
    #[expect(
        clippy::too_many_arguments,
        reason = "Creation preserves the provider's frozen intent and optional workspace context"
    )]
    pub(crate) fn reserve_git_with_content(
        &self,
        name: String,
        project: &Path,
        destination: &Path,
        branch: &str,
        new_branch: bool,
        revision: Option<&str>,
        request: &str,
        initial: Option<crate::features::task::initial::Initial>,
        copy: Vec<String>,
    ) -> Result<(Operation, bool)> {
        self.reserve_git_selected(
            name,
            project,
            destination,
            branch,
            new_branch,
            revision,
            request,
            initial,
            copy,
            None,
        )
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "Creation inputs and resolved selection remain separate"
    )]
    pub(crate) fn reserve_git_selected(
        &self,
        name: String,
        project: &Path,
        destination: &Path,
        branch: &str,
        new_branch: bool,
        revision: Option<&str>,
        request: &str,
        initial: Option<crate::features::task::initial::Initial>,
        copy: Vec<String>,
        selection: Option<&crate::checkout::base::Request>,
    ) -> Result<(Operation, bool)> {
        // Equal concurrent requests must not both fetch before the replay lookup.
        let admission = self.workspace_lock(&format!("creation:{request}"))?;
        let _admission = lock(&admission)?;
        if let Some(initial) = &initial {
            initial.document("")?;
        }
        crate::workspaces::model::creation_arguments(&name, request)?;
        crate::checkout::copy_coordination::validate(&copy)?;
        let (path, _) = git::destination(destination)?;
        // Retry lookup precedes source discovery: HEAD/branch may have moved since acceptance.
        let existing = |store: &storage::Store| -> Result<Option<Operation>> {
            store.state.refuse_retained_request(request)?;
            if let Some(op) = store.state.requested_operation(request) {
                if let Some(arguments) = &op.arguments
                    && let Some(intent) = &arguments.git
                    && arguments.name == name
                    && arguments.initial == initial
                    && arguments.copy == copy
                    && crate::checkout::base::same_request(arguments.selection.as_ref(), selection)
                    && intent.destination == path
                    && storage::binding(project)?.same(&intent.request_source)
                    && intent.branch == branch
                    && intent.new_branch == new_branch
                    && intent.revision_input.as_deref() == revision
                {
                    return Ok(Some(op.clone()));
                }
                return Err(Error::new(
                    "request_conflict",
                    "request ID already has different arguments",
                ));
            }
            Ok(None)
        };
        if let Some(op) = existing(&*lock(&self.store)?)? {
            return Ok((op, false));
        }
        // Git inspection never holds the shared registry transaction lock.
        // Validate local branch/destination/source before any remote effects. Use
        // HEAD only for this preflight; the actual base is selected below.
        let discover = if selection.is_some() {
            git::discover_for_base
        } else {
            git::discover
        };
        let preflight = discover(
            project,
            &path,
            branch.to_owned(),
            new_branch,
            if selection.is_some() && new_branch && revision.is_some() {
                Some("HEAD".into())
            } else {
                revision.map(str::to_owned)
            },
        );
        // Default discovery preserves the remote-namesake ambiguity refusal.
        let mut intent = preflight?;
        intent.revision_input = revision.map(str::to_owned);
        let resolved = self.git_selection(project, &mut intent, selection)?;
        // Content is written before the registry lock; declared first, its
        // cleanup on refusal runs after the guard below is released.
        let prepared = PreparedContent::prepare(self, initial.as_ref())?;
        // A racing equal request may have completed Git while discovery ran.
        let mut store = lock(&self.store)?;
        if let Some(op) = existing(&store)? {
            return Ok((op, false));
        }
        let arguments = Attach {
            selection: resolved,
            continuation: None,
            initial,
            name,
            // The project is the source checkout that holds this state.
            project: intent.source.clone(),
            // A reservation until the directory checkpoint records ownership.
            checkout: Binding {
                path: path.clone(),
                identity: intent.parent.identity.clone(),
            },
            git: Some(intent.clone()),
            gate: None,
            copy,
        };
        self.git_admission(&store, &intent, &arguments.project)?;
        self.register(&mut store, &arguments, request, prepared.as_ref())
    }

    fn git_selection(
        &self,
        project: &Path,
        intent: &mut Intent,
        selection: Option<&crate::checkout::base::Request>,
    ) -> Result<Option<crate::checkout::base::Selection>> {
        let revision = intent.revision_input.as_deref();
        Ok(if let Some(inputs) = selection {
            let (source, copy_source) = {
                let store = lock(&self.store)?;
                (
                    crate::checkout::base::source(
                        &store.state,
                        inputs.source.as_deref(),
                        if revision.is_some() {
                            &inputs.caller
                        } else {
                            project
                        },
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
            let git = git::Git::for_intent(intent);
            git::base::require_repository(&git, &source.path, &intent.common.path)?;
            let base = if intent.new_branch {
                git::base::resolve(&source.path, &inputs.base, revision, inputs.no_fetch)?
            } else {
                crate::checkout::base::Resolved {
                    reference: format!("refs/heads/{}", intent.branch),
                    commit: intent.commit.clone(),
                    freshness: "local".into(),
                    reason: "existing_branch".into(),
                }
            };
            intent.commit.clone_from(&base.commit);
            git::validate_mode(intent)?;
            Some(crate::checkout::base::Selection {
                request: inputs.clone(),
                requested_revisions: std::collections::BTreeMap::default(),
                bases: [("git".into(), base)].into(),
                copy_source,
            })
        } else {
            None
        })
    }

    fn git_admission(
        &self,
        store: &storage::Store,
        intent: &Intent,
        project: &Binding,
    ) -> Result<()> {
        let path = intent.destination.as_path();
        if self.stopping.load(std::sync::atomic::Ordering::SeqCst) {
            return Err(Error::new("manager_stopping", "manager is shutting down"));
        }
        for candidate in [&intent.source.path, &intent.common.path, path] {
            if crate::workspaces::project::overlaps_state(&store.root, candidate) {
                return Err(Error::new(
                    "path_overlap",
                    "source/metadata/destination must be outside the project's .hub/local",
                ));
            }
        }
        if path.starts_with(&intent.source.path)
            || intent.source.path.starts_with(path)
            || path.starts_with(&intent.common.path)
        {
            return Err(Error::new(
                "path_overlap",
                "destination must be outside source and Git metadata",
            ));
        }
        if store
            .state
            .workspaces
            .values()
            .any(|s| s.removal.is_none() && s.checkout.path.as_path() == path)
        {
            return Err(Error::new(
                "checkout_bound",
                "destination already reserved by a workspace",
            ));
        }
        // A removed workspace's confirmed cleanup keeps its path until it settles.
        crate::workspaces::removal::ensure_checkout_available(&store.state, path)?;
        for old in store.state.projects.values() {
            crate::workspaces::engine::same_location(&old.source, project)?;
        }
        Ok(())
    }

    pub(crate) fn prepare_git(
        &self,
        operation: &Operation,
        workspace: &mut Workspace,
        intent: &Intent,
        recover: bool,
    ) -> Result<()> {
        if let Some(receipt) = &workspace.git_receipt {
            git::inspect(intent, receipt)?;
            return Ok(());
        }
        if workspace.git_directory.is_none() {
            storage::verify(&intent.parent)?;
            git::absent(&intent.destination)?;
            std::fs::create_dir(&intent.destination)?;
            let directory = storage::binding(&intent.destination)?;
            storage::sync(&std::fs::File::open(&intent.parent.path)?)?;
            // A crash before this commit leaves an ambiguous existing path and refuses adoption.
            self.git_checkpoint(operation, |saved| {
                saved.checkout = directory.clone();
                saved.git_directory = Some(directory.clone());
            })?;
            workspace.checkout = directory.clone();
            workspace.git_directory = Some(directory);
        }
        let receipt = git::prepare(
            intent,
            workspace
                .git_directory
                .as_ref()
                .expect("directory checkpoint"),
            recover,
        )?;
        // Part of creating the branch: a resumed later step finds the receipt
        // and leaves whatever upstream the user has chosen since.
        if let Some(selection) = &operation.attach().selection
            && let Some(base) = selection.bases.get("git")
        {
            git::track_upstream(intent, base)?;
        }
        self.git_checkpoint(operation, |saved| saved.git_receipt = Some(receipt.clone()))?;
        workspace.git_receipt = Some(receipt);
        Ok(())
    }

    fn git_checkpoint(
        &self,
        operation: &Operation,
        update: impl FnOnce(&mut Workspace),
    ) -> Result<()> {
        let mut store = lock(&self.store)?;
        store.update(|state| {
            let current = &state.operations[&operation.id];
            if current.generation_id != operation.generation_id
                || current.phase != Phase::EffectPending
            {
                return Err(Error::new(
                    "stale_generation",
                    "provider checkpoint no longer owns the operation",
                ));
            }
            update(
                state
                    .workspaces
                    .get_mut(&operation.workspace_id)
                    .expect("workspace owner"),
            );
            Ok(())
        })
    }
}
