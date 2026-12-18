//! Translate a task or branch reference into the existing creation contract.
use crate::{
    interface::cli::{Cli, Command, WorkspaceCommand},
    workspaces::{self, Result},
};

pub(crate) fn resolve(cli: &Cli) -> Result<Option<Cli>> {
    let Command::Workspace {
        command:
            WorkspaceCommand::Create {
                names,
                branch,
                existing_branch,
                from,
                repo_from,
                provider,
                no_fetch,
                source,
                request_id,
                initial,
                ..
            },
    } = &cli.command
    else {
        return Ok(None);
    };
    let Some(name) = names.first().filter(|_| names.len() == 1) else {
        return Ok(None);
    };
    // Explicit revision choices retain literal workspace-name semantics. URL
    // inputs still derive their name and task, while the explicit branch wins.
    let explicit =
        branch.is_some() || from.is_some() || existing_branch.is_some() || !repo_from.is_empty();
    let original_initial = initial.normalized()?.unwrap_or_default();
    let options = serde_json::json!({"branch":branch,"existing_branch":existing_branch,
        "from":from,"repo_from":repo_from,"initial":original_initial});
    let options_marker = format!(
        "<!-- hub-reference: {} -->",
        canonic_hub_foundation::hash::digest(&serde_json::to_vec(&options)?)
    );
    let project = workspaces::project::for_creation(&cli.root, cli.root_explicit)?;
    if let Some(request) = request_id
        && let Some(replay) = replay(
            cli,
            &project.state,
            request,
            name,
            explicit,
            &original_initial,
            &options_marker,
        )?
    {
        return Ok(Some(replay));
    }
    if (explicit || source.is_some()) && canonic_hub_checkout::reference::parse(name)?.is_none() {
        return Ok(None);
    }
    if request_id.is_none() && canonic_hub_checkout::reference::parse(name)?.is_none() {
        let state = workspaces::storage::Store::snapshot(&project.state)?;
        // A registered literal name already has creation semantics, including
        // Gate's ready-workspace reuse. Do not add inferred task context to it.
        if state
            .workspaces
            .values()
            .any(|workspace| workspace.removal.is_none() && workspace.name == *name)
        {
            return Ok(None);
        }
    }
    let uses_gate = workspaces::gate(&project.root, cli.config.as_deref(), provider.as_deref())?;
    let source_root = if let Some(source) = source {
        let state = workspaces::storage::Store::snapshot(&project.state)?;
        crate::checkout::base::source(&state, Some(source), &cli.root, &project.root)?.path
    } else {
        project.root.clone()
    };
    let Some(selected) =
        canonic_hub_checkout::reference::resolve(&source_root, name, uses_gate, *no_fetch)?
    else {
        return Ok(None);
    };
    Ok(Some(apply(
        cli,
        selected,
        original_initial,
        explicit,
        &options_marker,
    )))
}

fn apply(
    cli: &Cli,
    selected: canonic_hub_checkout::reference::Resolved,
    original_initial: crate::features::task::initial::Initial,
    explicit: bool,
    options_marker: &str,
) -> Cli {
    let mut resolved = cli.clone();
    if let Command::Workspace {
        command:
            WorkspaceCommand::Create {
                names,
                initial,
                branch: new_branch,
                existing_branch: existing,
                from: revision,
                repo_from: bases,
                ..
            },
    } = &mut resolved.command
    {
        *names = vec![selected.name];
        *initial = original_initial;
        if initial.goal.is_none() && initial.goal_file.is_none() {
            initial.goal = selected.goal;
        }
        if initial.description.is_none() && initial.description_file.is_none() {
            initial.description = selected.description;
        }
        source_context(initial, &cli_name(cli), options_marker);
        if !explicit {
            if selected.existing {
                *existing = Some(selected.branch);
            } else {
                *new_branch = Some(selected.branch);
            }
            *revision = selected.revision;
            *bases = selected
                .repo_from
                .into_iter()
                .map(|(id, oid)| format!("{id}={oid}"))
                .collect();
        }
    }
    resolved
}

fn replay(
    cli: &Cli,
    state_path: &std::path::Path,
    request: &str,
    name: &str,
    explicit: bool,
    original_initial: &crate::features::task::initial::Initial,
    options_marker: &str,
) -> Result<Option<Cli>> {
    workspaces::model::creation_arguments("reference", request)?;
    let state = workspaces::storage::Store::snapshot(state_path)?;
    let Some(arguments) = state
        .requested_operation(request)
        .and_then(|op| op.arguments.as_ref())
    else {
        return Ok(None);
    };
    let description = arguments
        .initial
        .as_ref()
        .and_then(|i| i.description.as_deref());
    // Literal retries keep their original options so the provider can reject
    // an omitted explicit branch or revision, even after a branch was created.
    if description.is_none_or(|d| !d.contains("<!-- hub-reference:")) && arguments.name == name {
        return Ok(Some(cli.clone()));
    }
    if !description.is_some_and(|d| d.ends_with(&format!("\n\nSource: {name}"))) {
        return Ok(None);
    }
    if !description.is_some_and(|d| d.contains(options_marker)) {
        return Err(workspaces::Error::new(
            "request_conflict",
            "request ID already has different reference options",
        ));
    }
    // Replay precedes transport: acceptance may have made the absent branch,
    // and the metadata provider or remote can now be unavailable.
    let mut replay = cli.clone();
    if let Command::Workspace {
        command:
            WorkspaceCommand::Create {
                names,
                initial,
                branch,
                existing_branch,
                from,
                repo_from,
                ..
            },
    } = &mut replay.command
    {
        *names = vec![arguments.name.clone()];
        *initial = original_initial.clone();
        if initial.goal.is_none() {
            initial.goal = arguments.initial.as_ref().and_then(|i| i.goal.clone());
        }
        if initial.description.is_none() {
            initial.description = description.map(str::to_owned);
        } else {
            source_context(initial, &cli_name(cli), options_marker);
        }
        if !explicit {
            if let Some(git) = &arguments.git {
                if git.new_branch {
                    *branch = Some(git.branch.clone());
                } else {
                    *existing_branch = Some(git.branch.clone());
                }
                from.clone_from(&git.revision_input);
            } else if let Some(gate) = &arguments.gate {
                branch.clone_from(&gate.branch);
                *repo_from = arguments
                    .selection
                    .as_ref()
                    .map_or(&gate.repo_from, |s| &s.requested_revisions)
                    .iter()
                    .map(|(id, revision)| format!("{id}={revision}"))
                    .collect();
            }
        }
    }
    Ok(Some(replay))
}

fn cli_name(cli: &Cli) -> String {
    match &cli.command {
        Command::Workspace {
            command: WorkspaceCommand::Create { names, .. },
        } => names.first().cloned().unwrap_or_default(),
        _ => unreachable!("only creation resolves a reference"),
    }
}

fn source_context(
    initial: &mut crate::features::task::initial::Initial,
    reference: &str,
    options_marker: &str,
) {
    // Retain the original selector in ordinary task context. This also gives a
    // retry an exact identity without changing the persisted or IPC format.
    let marker = format!("{options_marker}\n\nSource: {reference}");
    if let Some(description) = &mut initial.description {
        if description != &marker && !description.ends_with(&format!("\n\n{marker}")) {
            if !description.is_empty() {
                description.push_str("\n\n");
            }
            description.push_str(&marker);
        }
    } else if initial.description_file.is_none() {
        initial.description = Some(marker);
    }
}
