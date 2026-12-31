//! Preparation outcomes and exact next calls, shared by live and saved inspection.
use crate::checkout::copy_coordination::INSTALL_NEEDED;
use crate::workspaces::{
    model::{Error, Operation, Phase, Workspace},
    project,
};
use serde_json::{Value, json};
use std::{collections::BTreeSet, fmt::Write, path::Path};

pub(crate) fn action(
    root: &Path,
    tool: &str,
    arguments: Value,
    command: &str,
    actor: &str,
    prerequisites: &str,
    confirmation: bool,
) -> Value {
    let mut arguments = arguments;
    arguments["project"] = json!(project::root_of(root));
    json!({"tool":tool,"arguments":arguments,"command":project::command(root, command),
        "actor":actor,"prerequisites":prerequisites,"confirmation_required":confirmation})
}

fn outcome(
    value: &Value,
    workspace: &Workspace,
    operation: &Operation,
    live: bool,
    fresh: bool,
) -> &'static str {
    let current = workspace.operation_id == operation.id;
    match operation.phase {
        Phase::Failed | Phase::Cancelled | Phase::RecoveryRequired => "blocked",
        Phase::Accepted | Phase::EffectPending if live && current => "pending",
        Phase::Succeeded
            if live
                && fresh
                && current
                && workspace.removal.is_none()
                && value["checkout_observation"] == "verified"
                && value["data_observation"] == "verified"
                && value.get("checkout_problem").is_none() =>
        {
            "ready"
        }
        _ => "unknown",
    }
}

/// What a running preparation is doing, from the checkpoints it has recorded.
fn step(workspace: &Workspace, operation: &Operation) -> String {
    let copied = || {
        operation.attach().copy.is_empty()
            || workspace
                .copies
                .as_ref()
                .is_some_and(|copies| copies.iter().all(|copy| copy.outcome.finished()))
    };
    let hook = || operation.checkout_hooks.as_ref()?.current();
    if operation.phase == Phase::Accepted {
        "Waiting to start".into()
    } else if workspace.git_receipt.is_none() && workspace.gate_receipt.is_none() {
        "Creating the checkout".into()
    } else if !copied() {
        "Copying files into the checkout".into()
    } else if let Some(hook) = hook() {
        format!("Running the checkout hook {hook}")
    } else {
        // Setup runs on both sides of the hooks.
        "Setting up the workspace".into()
    }
}

pub(crate) fn decorate(
    value: &mut Value,
    root: &Path,
    workspace: &Workspace,
    operation: &Operation,
    live: bool,
    fresh: bool,
) {
    if operation.cleanup.is_some()
        || operation.runtime_command.is_some()
        || !super::managed(operation)
    {
        return;
    }
    let arguments = operation.attach();
    let current = workspace.operation_id == operation.id;
    let outcome = outcome(value, workspace, operation, live, fresh);
    let mut next = vec![action(
        root,
        "operation_show",
        json!({"id":operation.id}),
        &format!("operation show {}", operation.id),
        "agent",
        "Read-only inspection of this exact attempt.",
        false,
    )];
    let mut blocker = if outcome == "blocked" {
        json!({"code":operation.detail.as_deref().unwrap_or("cancelled"),"message":operation.message.as_deref().unwrap_or("Preparation was cancelled; its effects must be inspected."),"context":operation.failure_context})
    } else if outcome == "unknown" && value.get("checkout_problem").is_some() {
        value["checkout_problem"].clone()
    } else {
        Value::Null
    };
    if outcome == "blocked" && current {
        let category = operation
            .failure_context
            .get("category")
            .and_then(Value::as_str);
        if category == Some("worktree_repository_set_mismatch") {
            blocker["required_choice"] = json!(
                "Identify compatible committed revisions explicitly from the reported source repository set, base_oids and policy_candidates; repository IDs cannot be remapped automatically."
            );
        }
        let commits_conflict = super::commits_conflict(operation);
        if commits_conflict {
            blocker["required_choice"] = json!(
                "The repositories' files conflict at the selected commits, so preparing the same selection fails again. Select a commit for every repository at which the reported paths agree."
            );
        }
        if category == Some("remote_branch_unselected")
            && operation
                .failure_context
                .get("preparation")
                .is_some_and(|p| p["state"] == "none")
        {
            if let (Some(gate), Some(repo), Some(remotes)) = (
                arguments.gate.as_ref(),
                operation
                    .failure_context
                    .get("repository")
                    .and_then(Value::as_str),
                operation
                    .failure_context
                    .get("remote_branches")
                    .and_then(Value::as_array),
            ) {
                for revision in remotes
                    .iter()
                    .filter_map(Value::as_str)
                    .take(8)
                    .chain(std::iter::once("HEAD"))
                {
                    let mut selectors = gate.repo_from.clone();
                    selectors.insert(repo.to_owned(), revision.to_owned());
                    let digest = crate::execution::process::digest(&json!({"operation":operation.id,"generation":operation.generation_id,"selectors":selectors})).expect("JSON proposal digest");
                    let request = &digest[..32];
                    let input = json!({"workspace":workspace.id,"operation":operation.id,"generation":operation.generation_id,"request_id":request,"repo_from":selectors});
                    let mut command = format!(
                        "workspace prepare -w {} --operation {} --generation {} --request-id {}",
                        workspace.id, operation.id, operation.generation_id, request
                    );
                    for (id, revision) in &selectors {
                        write!(
                            command,
                            " --repo-from {}",
                            crate::interface::output::shell_quote(&format!("{id}={revision}"))
                        )
                        .expect("writing to a string");
                    }
                    next.push(action(root, "workspace_prepare", input, &command, "user_choice", "Each branch-source alternative is a separate choice; preparation rechecks provider authority and absence before accepting it.", false));
                }
            }
        } else if commits_conflict || super::retryable(workspace, operation) {
            next.push(prepare_action(root, workspace, operation, commits_conflict));
        }
        next.push(abandon_action(root, &workspace.id));
    }
    value["preparation"] = json!({"outcome":outcome,"workspace_id":workspace.id,"operation_id":operation.id,"generation_id":operation.generation_id,
        "current_operation_id":workspace.operation_id,"blocker":blocker,"next_actions":next});
    if outcome == "pending" {
        value["preparation"]["step"] = json!(step(workspace, operation));
    }
}

/// The call that repeats a blocked preparation: as recorded, or with new
/// commits when the recorded ones conflict.
fn prepare_action(
    root: &Path,
    workspace: &Workspace,
    operation: &Operation,
    commits_conflict: bool,
) -> Value {
    // Hub has not identified compatible commits, so the caller adds
    // them; without them the call refuses and starts nothing.
    let (actor, prerequisites) = if commits_conflict {
        (
            "user_choice",
            "Add repo_from (CLI: --repo-from REPOSITORY=REVISION for each) with a commit for every repository at which the reported paths agree; an omitted repository uses its latest integration commit.",
        )
    } else if crate::checkout::hooks::awaits_approval(operation) {
        (
            "user",
            "This shows the user the command and asks whether to run it, in their terminal or in the MCP host's form, then continues with the same recorded selection.",
        )
    } else {
        (
            "agent",
            "This retries the same recorded selection and requires the reported prerequisite to be available.",
        )
    };
    let command = format!(
        "workspace prepare -w {} --operation {} --generation {}",
        workspace.id, operation.id, operation.generation_id
    );
    action(
        root,
        "workspace_prepare",
        json!({"workspace":workspace.id,"operation":operation.id,"generation":operation.generation_id}),
        &command,
        actor,
        prerequisites,
        false,
    )
}

/// The user-confirmed removal that abandons an unfinished preparation.
pub(crate) fn abandon_action(root: &Path, workspace: &str) -> Value {
    action(
        root,
        "workspace_remove",
        json!({"workspace":workspace}),
        &format!("workspace remove -w {workspace}"),
        "user",
        "Abandons the preparation, deleting only what its preview proves Hub created and freeing the workspace name and destination.",
        true,
    )
}

/// A copyable command bound to the project that retries a blocked creation
/// with its recorded selection.
pub(crate) fn retry_command(root: &Path, workspace: &str) -> String {
    project::command(root, &format!("workspace prepare -w {workspace}"))
}

pub(super) fn selection_refusal(
    root: &Path,
    workspace: &Workspace,
    operation: &Operation,
) -> Error {
    let option = if operation.attach().git.is_some() {
        "--from REV"
    } else {
        "--repo-from REPOSITORY=REVISION"
    };
    let mut error = Error::new(
        "preparation_selection_required",
        format!(
            "Choose a compatible source revision with {option}; inspect the blocker and its available choices"
        ),
    );
    let mut view = json!({});
    decorate(&mut view, root, workspace, operation, false, false);
    let preparation = &mut view["preparation"];
    error
        .context
        .insert("blocker".into(), preparation["blocker"].take());
    error
        .context
        .insert("next_actions".into(), preparation["next_actions"].take());
    error
}

pub(crate) fn summary(value: &Value) -> Option<String> {
    if value["operation"]["cleanup"].is_object()
        || (value["advisory"] == true && value.get("cleanup").is_some())
    {
        return None;
    }
    for workspace in [value, &value["workspace"]] {
        let removing = &workspace["removing"];
        if let (Some(id), Some(command)) = (
            workspace["id"].as_str(),
            removing["next_actions"][0]["command"].as_str(),
        ) {
            return Some(removing["step"].as_str().map_or_else(
                || format!("The removal of workspace {id} did not finish. Inspect it with `{command}`"),
                |step| format!("Workspace {id} is being removed. Current step: {step}. Follow it with `{command}`"),
            ));
        }
    }
    let preparation = value.get("preparation").or_else(|| {
        value
            .get("workspace")
            .and_then(|workspace| workspace.get("preparation"))
    })?;
    let mut text = format!(
        "Workspace {} preparation: {}.",
        preparation["workspace_id"].as_str()?,
        preparation["outcome"].as_str()?
    );
    if let Some(step) = preparation["step"].as_str() {
        write!(text, " Current step: {step}.").expect("writing to a string");
    }
    if let Some(message) = preparation["blocker"]["message"].as_str() {
        text.push(' ');
        text.push_str(message);
    }
    if let Some(choice) = preparation["blocker"]["required_choice"].as_str() {
        write!(text, "\n{choice}").expect("writing to a string");
    }
    for note in notes(&value["workspace"]) {
        write!(text, "\n{note}").expect("writing to a string");
    }
    let setup = value
        .get("agent_setup")
        .unwrap_or(&value["workspace"]["agent_setup"]);
    let action = &setup["next_action"];
    if let Some(message) = setup["message"].as_str() {
        write!(text, "\n{message}").expect("writing to a string");
        if let Some(command) = action["command"].as_str() {
            write!(text, " with `{command}`").expect("writing to a string");
        }
    }
    if let Some(reason) = setup["reason"]["message"].as_str() {
        write!(text, "\nWhy: {reason}").expect("writing to a string");
    }
    if let (Some(message), Some(command)) = (
        action["message"].as_str(),
        action["then"]["command"].as_str(),
    ) {
        write!(text, "\n{message} with `{command}`").expect("writing to a string");
    }
    if let (Some(prerequisites), Some(command)) = (
        action["checkout_setup"]["prerequisites"].as_str(),
        action["checkout_setup"]["command"].as_str(),
    ) {
        write!(text, "\n{prerequisites} with `{command}`").expect("writing to a string");
    }
    if let Some(command) = setup["project_review"]["command"].as_str() {
        write!(
            text,
            "\nReview setup for future workspaces with `{command}`"
        )
        .expect("writing to a string");
    }
    if let Some(step) = shield_step(value) {
        write!(text, "\n{step}").expect("writing to a string");
    }
    Some(text)
}

/// Shield's message and command for the checkout, unless nothing is left to do.
pub(crate) fn shield_step(value: &Value) -> Option<String> {
    let shield = value.get("shield").unwrap_or(&value["workspace"]["shield"]);
    let message = shield["message"].as_str()?;
    let command = shield["next_action"]["command"].as_str()?;
    Some(format!("{message}. Next: `{command}`"))
}

/// What a new checkout still lacks, for the result of the request that made it.
/// Later inspection keeps the same facts in its `copies` and `hooks`.
pub(crate) fn notes(workspace: &Value) -> impl Iterator<Item = String> {
    [installs(workspace), skipped_hooks(workspace)]
        .into_iter()
        .flatten()
}

/// The copied dependency folders that need an install, named with the lockfile
/// that shows it.
fn installs(workspace: &Value) -> Option<String> {
    const NAMED: usize = 5;
    // A folder several patterns match has one row for each.
    let folders: BTreeSet<_> = workspace["copies"]
        .as_array()?
        .iter()
        .filter_map(|copy| {
            let reason = copy["message"].as_str()?.strip_prefix(INSTALL_NEEDED)?;
            Some(format!("{} ({reason})", copy["path"].as_str()?))
        })
        .collect();
    if folders.is_empty() {
        return None;
    }
    let mut named = folders.iter().take(NAMED).cloned().collect::<Vec<_>>();
    if folders.len() > NAMED {
        named.push(format!("{} more", folders.len() - NAMED));
    }
    let ran = after_checkout(workspace)
        .any(|hook| hook["action"] == "command" && hook["status"] == "completed");
    Some(format!(
        "Copied dependencies need an install{}: {}.",
        if ran {
            " unless a checkout hook ran one"
        } else {
            ""
        },
        named.join(", ")
    ))
}

/// The checkout hooks that didn't run because the user hasn't approved their
/// commands, with the step that changes it for later workspaces.
fn skipped_hooks(workspace: &Value) -> Option<String> {
    let skipped: Vec<_> = after_checkout(workspace)
        .filter(|hook| hook["status"] == "skipped")
        .collect();
    let command = skipped.first()?["next_action"]["command"].as_str()?;
    let ids: Vec<_> = skipped
        .iter()
        .filter_map(|hook| hook["id"].as_str())
        .collect();
    Some(format!(
        "Skipped checkout hooks the user hasn't approved: {}. The user can approve them for later workspaces with `{command}`.",
        ids.join(", ")
    ))
}

fn after_checkout(workspace: &Value) -> impl Iterator<Item = &Value> {
    workspace["hooks"]["after_checkout"]
        .as_array()
        .into_iter()
        .flatten()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// A Shield refusal after an otherwise ready creation is in the text a
    /// person or agent reads first, with the step that settles it.
    #[test]
    fn the_summary_names_shields_step_when_shield_isnt_set_up() {
        let created = json!({"workspace": {
            "preparation": {"workspace_id": "acme", "outcome": "ready"},
            "agent_setup": {"status": "configured"},
            "shield": {"status": "setup_required", "message": "Shield needs its setup",
                "next_action": {"command": "shield --project /acme setup"}}}});
        let text = summary(&created).unwrap();
        assert!(
            text.starts_with("Workspace acme preparation: ready."),
            "{text}"
        );
        assert!(
            text.ends_with("\nShield needs its setup. Next: `shield --project /acme setup`"),
            "{text}"
        );
        let configured = json!({"preparation": {"workspace_id": "acme", "outcome": "ready"},
            "shield": {"status": "configured"}});
        assert_eq!(
            summary(&configured).unwrap(),
            "Workspace acme preparation: ready."
        );
    }

    /// What the new checkout still lacks is in the text of the request that
    /// made it, and nothing is added when it lacks nothing.
    #[test]
    fn the_summary_names_outdated_dependencies_and_skipped_hooks_once() {
        let created = |hook: Value| {
            json!({"workspace": {
                "preparation": {"workspace_id": "acme", "outcome": "ready"},
                "copies": [
                    {"pattern": "**/node_modules", "path": "node_modules", "outcome": "cloned",
                        "message": "install needed: yarn.lock differs from the copy source"},
                    {"pattern": "node_modules", "path": "node_modules", "outcome": "cloned",
                        "message": "install needed: yarn.lock differs from the copy source"},
                    {"pattern": ".env", "path": ".env", "outcome": "copied",
                        "message": "may be stale: copied from revision 1"},
                ],
                "hooks": {"after_checkout": [hook]}}})
        };
        let skipped = created(
            json!({"id": "build", "action": "command", "status": "skipped",
            "next_action": {"command": "hub --project /acme hook approve"}}),
        );
        assert_eq!(
            summary(&skipped).unwrap().lines().collect::<Vec<_>>(),
            [
                "Workspace acme preparation: ready.",
                "Copied dependencies need an install: node_modules (yarn.lock differs from the copy source).",
                "Skipped checkout hooks the user hasn't approved: build. The user can approve them for later workspaces with `hub --project /acme hook approve`.",
            ]
        );
        let ran = created(json!({"id": "build", "action": "command", "status": "completed"}));
        let text = summary(&ran).unwrap();
        assert!(text.contains("unless a checkout hook ran one"), "{text}");
        // Inspecting the workspace later returns it without the wrapper.
        assert_eq!(
            summary(&skipped["workspace"]).unwrap(),
            "Workspace acme preparation: ready."
        );
    }
}
