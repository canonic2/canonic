//! Exact human reviews for conflicting or cancelled confirmed setup publication.
use super::{
    Plan, Registration, claude_permissions, codex_permissions, files, legacy, pending, read_file,
    reconcile, registration, setup,
};
use crate::review::{Checkpoint, Context, Error, project, storage::Store};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{collections::BTreeSet, path::Path};
#[cfg(test)]
mod tests;

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub(in crate::review) enum Action {
    Review,
    Cancel,
}

pub(in crate::review) struct Prepared {
    metadata: Value,
    original: Plan,
    plan: Option<Plan>,
    action: Action,
    preserved: Vec<String>,
    registration: Option<Registration>,
}

pub(in crate::review) fn prepare(
    root: &Path,
    metadata: &Value,
    action: Action,
) -> Result<Prepared, Error> {
    let original = pending(metadata)?.ok_or(Error::Invalid(
        "there is no interrupted setup to review or cancel",
    ))?;
    let committed = registration(metadata)?;
    let native_key = claude_permissions::publication_key(&original)?;
    let native_started = native_key
        .as_ref()
        .map(|key| metadata[claude_permissions::PUBLICATION] == key.as_str());
    if action == Action::Review && native_key.is_some() {
        // Apply requires an activation's own revision, even when the plan
        // also names one. Don't offer a review that cannot be published.
        let revision = super::activation::publication_owner(metadata, None, true)?
            .or(original.policy_revision.as_deref());
        if let Some(revision) = revision
            && crate::review::files::load(root)?.evaluator.revision() != revision
        {
            return Err(Error::StaleSnapshot);
        }
        claude_permissions::validate(root, &original)?;
    }
    if action == Action::Review {
        codex_permissions::validate(root, &original)?;
    }
    let ownership = super::validate_pending_ownership(metadata);
    if action == Action::Review {
        ownership.as_ref().map_err(|_| Error::StaleSnapshot)?;
    }
    let rebased = if ownership.is_err() {
        Err(Error::StaleSnapshot)
    } else {
        rebase(root, &original, action, native_started)
    };
    let (plan, preserved) = match (action, rebased) {
        (_, Ok((plan, preserved))) if preserved.is_empty() => (Some(plan), preserved),
        (Action::Review, Ok(_)) => {
            return Err(Error::Invalid(
                "an opaque integration asset changed; call mcp_setup with pending cancel to preserve it without importing ownership",
            ));
        }
        (Action::Review, Err(error)) => return Err(error),
        (Action::Cancel, _) => (None, affected_paths(&original)),
    };
    let mut registered = committed.clone();
    if plan.is_none() {
        drop_affected(&mut registered, &preserved);
        retain_proven_roots(root, committed.as_ref(), &mut registered);
        drop_affected(&mut registered, &[]);
    }
    let mut prepared = Prepared {
        metadata: metadata.clone(),
        original,
        plan,
        action,
        preserved,
        registration: registered,
    };
    if action == Action::Cancel
        && let Some(plan) = prepared.plan.as_mut()
    {
        let roots = plan
            .desired
            .as_ref()
            .map(|r| super::access_roots::owned(Some(r)))
            .transpose()?;
        plan.previous.clone_from(&committed);
        plan.desired.clone_from(&committed);
        if let (Some(desired), Some(roots)) = (plan.desired.as_mut(), roots) {
            super::access_roots::record(desired, roots);
        }
    }
    let invalid_legacy = prepared
        .plan
        .as_ref()
        .is_some_and(|plan| legacy::validate_plan(plan).is_err());
    if action == Action::Review && invalid_legacy {
        return Err(Error::Invalid(
            "a legacy interceptor asset changed; call mcp_setup with pending cancel to preserve the edited asset without importing ownership",
        ));
    }
    let private_cancel = action == Action::Cancel
        && prepared
            .plan
            .as_ref()
            .is_some_and(|plan| super::privacy::validate(root, plan).is_err());
    if action == Action::Cancel
        && (private_cancel
            || invalid_legacy
            || prepared.plan.is_some()
                && serde_json::to_vec(&prepared.review(root))
                    .map_err(|_| Error::Invalid("cancellation review encoding"))?
                    .len()
                    > 24 * 1024)
    {
        prepared.plan = None;
        prepared.preserved = affected_paths(&prepared.original);
        prepared.registration.clone_from(&committed);
        drop_affected(&mut prepared.registration, &prepared.preserved);
        retain_proven_roots(root, committed.as_ref(), &mut prepared.registration);
        drop_affected(&mut prepared.registration, &[]);
    }
    Ok(prepared)
}

impl Prepared {
    pub(in crate::review) fn review(&self, root: &Path) -> Value {
        let mut review = setup::preview(root, self.plan.as_ref());
        review["operation"] = json!(if self.action == Action::Cancel {
            "cancel interrupted agent setup"
        } else {
            "review conflicting agent setup"
        });
        review["pending"] = json!(self.action);
        review["unclassified_recovery"] = json!(self.plan.as_ref().is_some_and(|plan| {
            plan.files
                .iter()
                .any(|file| legacy::asset_path(&file.path) && file.before != file.after)
        }));
        review["preserved_paths"] = json!(self.preserved);
        if self.plan.is_none() {
            let previous = registration(&self.metadata).ok().flatten();
            let after = self.registration.as_ref();
            let dropped_agents: Vec<_> = previous
                .as_ref()
                .into_iter()
                .flat_map(|registered| {
                    registered
                        .agents
                        .keys()
                        .filter(|agent| after.is_none_or(|r| !r.agents.contains_key(*agent)))
                        .chain(registered.mcp_surfaces.keys().filter(|agent| {
                            after.is_none_or(|r| !r.mcp_surfaces.contains_key(*agent))
                        }))
                })
                .collect();
            review["dropped_ownership"] = json!({
                "agents": dropped_agents,
                "private_launch_agents":previous.as_ref().into_iter().flat_map(|registered|registered.connections.keys()).filter(|agent|after.is_none_or(|registered|!registered.connections.contains_key(*agent))).collect::<Vec<_>>(),
                "legacy_interceptor":previous.as_ref().is_some_and(|registered|registered.interceptor.is_some()) && after.is_none_or(|registered|registered.interceptor.is_none()),
                "host":previous.as_ref().and_then(|registered|registered.definition.as_ref()).filter(|_|after.is_none_or(|registered|registered.definition.is_none())).map(|definition|definition.host().id)
            });
        }
        review["effect"] = if self.plan.is_none() {
            json!(
                "Cancel the pending publication without editing any host file. Unreadable, oversized or manually conflicting files are preserved. Affected registration and private launcher authority are dropped; preserved files are not claimed healthy or managed."
            )
        } else if self.action == Action::Cancel {
            json!(
                "Restore the prior committed integration fragments while preserving unrelated settings. The pending plan stays durable until that restoration finishes."
            )
        } else {
            json!(
                "Publish the originally approved integration fragments against the exact current files shown in this new review. Unrelated settings stay intact."
            )
        };
        let unproven = super::access_roots::unproven(&self.original).unwrap_or_default();
        if !unproven.is_empty() {
            review["potential_unmanaged_write_roots"] = json!(unproven);
            review["effect"] = json!(format!(
                "{} Pending directory-access additions may already be present without proven ownership. Review the listed candidates and keep user-owned entries. To return an intended grant to Shield management, remove that entry manually before running shield mcp setup.",
                review["effect"].as_str().unwrap_or_default()
            ));
        }
        review
    }

    pub(in crate::review) fn commit(
        self,
        context: &Context,
        checkpoint: Checkpoint<'_>,
    ) -> Result<Value, Error> {
        crate::review::project::checkpoint(context)?;
        let publication = crate::review::publication::ProjectionLease::acquire(
            Path::new(&context.project_root),
            checkpoint,
        )?;
        if let Some(plan) = &self.plan {
            Store::open(Path::new(&context.project_root))?.update_checkpoint(
                context,
                checkpoint,
                |state| {
                    if state.operator["integration"] != self.metadata["integration"]
                        || state.operator["integration_pending"]
                            != self.metadata["integration_pending"]
                    {
                        return Err(Error::StaleSnapshot);
                    }
                    files::validate_plan_recovery(Path::new(&context.project_root), plan)?;
                    if plan.touches_shared() {
                        reconcile::reconcile(
                            ".mcp.json",
                            plan.before.as_deref(),
                            super::shared_after(plan),
                            read_file(Path::new(&context.project_root))?.as_deref(),
                        )?;
                    }
                    checkpoint()?;
                    state.operator["integration_pending"] = json!(plan);
                    record_review(state, context);
                    checkpoint()?;
                    Ok(json!({}))
                },
            )?;
            let mut metadata = self.metadata.clone();
            metadata["integration_pending"] = json!(plan);
            let mut receipt = setup::finish_guarded(
                context,
                &metadata,
                Some(plan),
                None,
                checkpoint,
                &publication,
            )?;
            receipt["pending_resolution"] = json!(self.action);
            return Ok(receipt);
        }
        checkpoint()?;
        Store::open(Path::new(&context.project_root))?.update_checkpoint(
            context,
            checkpoint,
            |state| {
                if state.operator["integration"] != self.metadata["integration"]
                    || state.operator["integration_pending"] != self.metadata["integration_pending"]
                {
                    return Err(Error::StaleSnapshot);
                }
                let previous = registration(&state.operator)?;
                crate::review::session_grants::preserve_integration(
                    state,
                    previous.as_ref(),
                    self.registration.as_ref(),
                )?;
                state.operator["integration"] = json!(self.registration);
                state.operator["integration_pending"] = Value::Null;
                if let Some(metadata) = state.operator.as_object_mut() {
                    metadata.remove("integration_publication");
                    metadata.remove(claude_permissions::PUBLICATION);
                }
                let digest = crate::json::fingerprint(&json!(self.original))
                    .map_err(|_| Error::Invalid("cancelled setup encoding"))?;
                state.operator["integration_cancelled"] =
                    json!({"plan_digest":digest,"preserved_paths":self.preserved});
                record_review(state, context);
                checkpoint()?;
                Ok(json!({}))
            },
        )?;
        let mut receipt = project::status(context)?;
        receipt["pending_resolution"] = json!("cancel");
        receipt["preserved_paths"] = json!(self.preserved);
        receipt["host_files_changed"] = json!(false);
        receipt["next_action"] = json!(
            "The interrupted publication is cancelled. Preserved host files remain unverified; review mcp_setup with explicit agents before relying on those integrations."
        );
        Ok(receipt)
    }
}

pub(in crate::review) fn record_review(state: &mut crate::review::model::State, context: &Context) {
    let review_id = state.id("integration-review");
    let marker = json!({"project_id":state.project_id,"review_id":review_id});
    state.operator["integration_review"] = marker.clone();
    let mut event = state.event(
        "integration_review_confirmed",
        context,
        json!({}),
        json!({}),
        json!({"review_channel":marker}),
    );
    event["operator"]["mechanism"] = json!(if context.surface == "mcp" {
        "host-elicitation"
    } else {
        "operator-cli"
    });
    state.record(event);
}

fn rebase(
    root: &Path,
    original: &Plan,
    action: Action,
    native_started: Option<bool>,
) -> Result<(Plan, Vec<String>), Error> {
    let current = if original.touches_shared() {
        read_file(root)?
    } else {
        None
    };
    let mode = if action == Action::Review {
        reconcile::Conflict::ReplaceOwned
    } else {
        reconcile::Conflict::KeepCurrent
    };
    let (before, after) = match action {
        Action::Review => (original.before.as_deref(), super::shared_after(original)),
        Action::Cancel => (super::shared_after(original), original.before.as_deref()),
    };
    let (merged, conflict) = if original.touches_shared() {
        reconcile::resolve(".mcp.json", before, after, current.as_deref(), mode)?
    } else {
        (None, false)
    };
    let mut preserved = if conflict {
        vec![".mcp.json".into()]
    } else {
        vec![]
    };
    let mut desired = if action == Action::Review {
        original.desired.clone()
    } else {
        original.previous.clone()
    };
    let changes = rebase_files(
        root,
        original,
        action,
        native_started,
        &mut preserved,
        &mut desired,
    )?;
    let after = merged.unwrap_or_else(|| {
        if current.is_some() {
            "{}\n".into()
        } else {
            String::new()
        }
    });
    Ok((
        Plan {
            targets: original.targets.clone(),
            scope_reason: if action == Action::Cancel && native_started.is_some() {
                Some(claude_permissions::CANCEL_REASON.into())
            } else {
                original.scope_reason.clone()
            },
            policy_revision: original.policy_revision.clone(),
            prefix_review: original.prefix_review.clone(),
            before: current,
            after,
            previous: original.previous.clone(),
            desired,
            files: changes,
            handed_over: if action == Action::Review {
                original.handed_over.clone()
            } else {
                vec![]
            },
            claude_mcp_bindings: if action == Action::Review {
                original.claude_mcp_bindings.clone()
            } else {
                claude_permissions::Bindings::new()
            },
            codex_mcp_bindings: if action == Action::Review {
                original.codex_mcp_bindings.clone()
            } else {
                codex_permissions::Bindings::new()
            },
        },
        preserved,
    ))
}

fn rebase_files(
    root: &Path,
    original: &Plan,
    action: Action,
    native_started: Option<bool>,
    preserved: &mut Vec<String>,
    desired: &mut Option<Registration>,
) -> Result<Vec<files::Change>, Error> {
    let mode = if action == Action::Review {
        reconcile::Conflict::ReplaceOwned
    } else {
        reconcile::Conflict::KeepCurrent
    };
    let review = action == Action::Review;
    let previous_roots = super::access_roots::owned(original.previous.as_ref())?;
    let desired_roots = super::access_roots::owned(original.desired.as_ref())?;
    let mut changes = vec![];
    for file in &original.files {
        let current = if legacy::asset_path(&file.path) {
            files::read_legacy(root, &file.path)?
        } else {
            files::read(root, &file.path)?
        };
        let agent = super::access_roots::agent_for(&file.path).filter(|agent| {
            previous_roots.contains_key(*agent) || desired_roots.contains_key(*agent)
        });
        let after = match agent {
            None => rebase_file(
                original,
                action,
                native_started,
                mode,
                file,
                current.as_deref(),
                preserved,
            )?,
            Some(agent) => {
                // The roots member is recovered on its own: pending additions
                // stay unproven while the rest of the file is reconciled.
                let (member, roots) =
                    super::access_roots::recover(original, agent, current.as_deref(), review)?;
                if let Some(desired) = desired.as_mut() {
                    let mut ownership = super::access_roots::owned(Some(&*desired))?;
                    ownership.remove(agent);
                    if !roots.is_empty() {
                        ownership.insert(agent.to_owned(), roots);
                    }
                    super::access_roots::record(desired, ownership);
                }
                let stripped = files::Change {
                    path: file.path.clone(),
                    before: super::access_roots::without(agent, file.before.as_deref())?,
                    after: super::access_roots::without(agent, file.after.as_deref())?,
                };
                let rest = super::access_roots::without(agent, current.as_deref())?;
                let rest = rebase_file(
                    original,
                    action,
                    native_started,
                    mode,
                    &stripped,
                    rest.as_deref(),
                    preserved,
                )?;
                super::access_roots::with_member_of(agent, rest.as_deref(), member.as_deref())?
            }
        };
        if after != current {
            changes.push(files::Change {
                path: file.path.clone(),
                before: current,
                after,
            });
        }
    }
    Ok(changes)
}

/// The recovered content of one planned file against `current`; `current`
/// itself when it stays as it is. Conflicts and preserved legacy assets are
/// added to `preserved`.
fn rebase_file(
    original: &Plan,
    action: Action,
    native_started: Option<bool>,
    mode: reconcile::Conflict,
    file: &files::Change,
    current: Option<&str>,
    preserved: &mut Vec<String>,
) -> Result<Option<String>, Error> {
    if let Some(started) = native_started.filter(|_| file.path == claude_permissions::SETTINGS) {
        let at_before = claude_permissions::same_settings(current, file.before.as_deref())?;
        let at_after = claude_permissions::same_settings(current, file.after.as_deref())?;
        if action == Action::Cancel {
            return claude_permissions::cancel_settings(original, current, started && at_after);
        }
        if !at_before && started != at_after {
            return Err(Error::Invalid(
                "native permission ownership is ambiguous. Cancel the pending setup and review the current settings",
            ));
        }
        reconcile::reconcile(
            &file.path,
            file.before.as_deref(),
            file.after.as_deref(),
            current,
        )?;
    }
    if action == Action::Cancel && legacy::asset_path(&file.path) && file.before != file.after {
        preserved.push(file.path.clone());
        return Ok(current.map(str::to_owned));
    }
    let (before, after) = if action == Action::Review {
        (file.before.as_deref(), file.after.as_deref())
    } else {
        (file.after.as_deref(), file.before.as_deref())
    };
    let (mut after, conflict) = reconcile::resolve(&file.path, before, after, current, mode)?;
    if conflict {
        preserved.push(file.path.clone());
    }
    if action == Action::Cancel && file.path == codex_permissions::CONFIG {
        after = codex_permissions::cancel_settings(original, after.as_deref())?;
    }
    Ok(after)
}

fn affected_paths(plan: &Plan) -> Vec<String> {
    let mut paths: BTreeSet<String> = plan
        .files
        .iter()
        .filter(|file| file.before != file.after)
        .map(|file| file.path.clone())
        .collect();
    if plan.before.as_deref() != super::shared_after(plan) {
        paths.insert(".mcp.json".into());
    }
    paths.into_iter().collect()
}

fn retain_proven_roots(
    root: &Path,
    committed: Option<&Registration>,
    registered: &mut Option<Registration>,
) {
    let Some(registered) = registered else { return };
    let Ok(previous) = super::access_roots::owned(committed) else {
        return;
    };
    let mut retained = super::access_roots::Ownership::new();
    for (agent, roots) in previous {
        let Some(destination) = canonic_agent_kit::access::destination(&agent) else {
            continue;
        };
        // Unreadable settings are not evidence that proven ownership vanished.
        let present = files::read(root, destination.file)
            .ok()
            .and_then(|current| {
                canonic_agent_kit::access::present(destination, current.as_deref()).ok()
            });
        // State-only cancellation cannot prove a pending write, but must
        // retain committed ownership of surviving occurrences so later
        // upkeep can revoke them.
        let kept: super::access_roots::Roots = match present {
            Some(present) => roots
                .into_iter()
                .filter(|root| present.contains(root))
                .collect(),
            None => roots,
        };
        if !kept.is_empty() {
            retained.insert(agent, kept);
        }
    }
    super::access_roots::record(registered, retained);
}

fn drop_affected(registration: &mut Option<Registration>, paths: &[String]) {
    let Some(registered) = registration else {
        return;
    };
    let proven_roots = super::access_roots::owned(Some(registered)).unwrap_or_default();
    for adapter in crate::agents::ADAPTERS {
        let spec = adapter.spec();
        if paths.iter().any(|path| {
            path == spec.hooks_path
                || spec.mcp_path == Some(path.as_str())
                || spec.prefix_rules_path == Some(path.as_str())
                || (path == ".mcp.json" && spec.mcp_path.is_none())
        }) {
            registered.agents.remove(spec.id);
            registered.connections.remove(spec.id);
            registered.default_mode.remove(spec.id);
            if spec.id == "claude" {
                registered.claude_mcp_permissions.clear();
            }
            if spec.id == "codex" {
                registered.codex_mcp_permissions.clear();
            }
        }
    }
    registered.mcp_surfaces.retain(|id, installation| {
        !paths.iter().any(|path| {
            path == &installation.path
                || super::mcp_surfaces::surface_paths(id).contains(&path.as_str())
        })
    });
    if paths.iter().any(|path| legacy::asset_path(path)) {
        registered.interceptor = None;
    }
    if let Some(host) = registered
        .definition
        .as_ref()
        .map(super::host_definition::Definition::host)
        && paths
            .iter()
            .any(|path| [host.path, host.local_path].contains(&path.as_str()))
    {
        registered.definition = None;
        let retained: BTreeSet<String> = registered
            .connections
            .keys()
            .filter(|agent| registered.covers(agent))
            .cloned()
            .collect();
        registered.connections.retain(|agent, _| {
            retained.contains(agent)
                || crate::agents::find(agent)
                    .is_none_or(|adapter| !adapter.supports_published_hooks())
        });
        if !registered.native_covers("claude") {
            registered.claude_mcp_permissions.clear();
        }
        if !registered.native_covers("codex") {
            registered.codex_mcp_permissions.clear();
        }
    }
    // Native connection authority may be dropped while committed root
    // ownership remains useful for a later safe withdrawal.
    let no_roots = proven_roots.is_empty();
    super::access_roots::record(registered, proven_roots);
    if no_roots
        && registered.agents.is_empty()
        && registered.mcp_surfaces.is_empty()
        && registered.interceptor.is_none()
        && registered.definition.is_none()
    {
        *registration = None;
    }
}
