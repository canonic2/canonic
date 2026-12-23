//! The Claude Code conversation a terminal opens. Hub chooses the session ID
//! of a new one, so a later terminal can continue it. The launch command in
//! the execution's saved plan is the only record of that ID.

use super::{Duration, Error, Path, Result, check_terminal_cancellation, json, model, thread};
use crate::{
    execution::graph::Execution,
    features::agents::read::command_plan,
    integrations::{
        agent_config::publication::checkout::claude_user_config_dir,
        mcp_config::bridge::new_project_id as new_uuid,
    },
    workspaces::storage::{self, history},
};
use canonic_agent_kit::claude::{UserConfigDir, session};
use model::{Registry, Tag, Workspace};
use std::{
    fs::{File, TryLockError},
    ops::Bound,
};

/// The launch arguments that name the conversation: a new one, or the one
/// `resume` selects by execution or session ID. Other agents take none.
pub(super) fn arguments(
    root: &Path,
    state: &Registry,
    workspace: &Workspace,
    kind: &str,
    resume: Option<&str>,
) -> Result<Vec<String>> {
    let Some(resume) = resume else {
        if kind != "claude" {
            return Ok(Vec::new());
        }
        let id = new_uuid().map_err(|error| Error::new("identity", error.to_string()))?;
        return Ok(session::start(&id).into());
    };
    if kind != "claude" {
        return Err(Error::new(
            "agent_capability",
            format!(
                "Hub can resume only Claude Code conversations in a terminal; start {kind} without resume"
            ),
        ));
    }
    let profile = claude_user_config_dir()
        .map_err(|error| Error::new("agent_claude_profile_unavailable", error.to_string()))?;
    let id = selected(root, state, workspace, resume)?;
    check_idle(state, workspace, &id)?;
    check_folder(&profile, workspace, &id)?;
    Ok(session::resume(&id).into())
}

/// Lets one launch at a time resume a conversation in the project. Holding
/// this from before the registry is read until the terminal is admitted keeps
/// two launches from both finding the conversation free.
pub(super) fn turn(root: &Path, cancelled: Option<&(dyn Fn() -> bool + Sync)>) -> Result<File> {
    let path = root.join("agent-resume.lock");
    let file = storage::options()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&path)?;
    storage::regular(&path)?;
    loop {
        match file.try_lock() {
            Ok(()) => return Ok(file),
            Err(TryLockError::WouldBlock) => {
                check_terminal_cancellation(cancelled)?;
                thread::sleep(Duration::from_millis(50));
            }
            Err(TryLockError::Error(error)) => return Err(error.into()),
        }
    }
}

/// The session ID that `resume` names in `workspace`.
fn selected(root: &Path, state: &Registry, workspace: &Workspace, resume: &str) -> Result<String> {
    if session::is_id(resume) {
        return Ok(resume.to_owned());
    }
    if !model::valid_id(resume) {
        return Err(Error::new(
            "invalid_arguments",
            "resume takes the execution ID of an ended Claude Code terminal, or a Claude Code session ID",
        ));
    }
    let archived = history::with_history_of(state, root, resume)?;
    let state = archived.as_ref().unwrap_or(state);
    let execution = state.executions.executions.get(resume).ok_or_else(|| {
        missing("Hub has no record of that execution in this project. Check the ID with agent_show")
    })?;
    if execution.workspace_id != workspace.id {
        let mut error = Error::new(
            "agent_session_elsewhere",
            "that agent ran in another workspace; resume it there",
        );
        error
            .context
            .insert("workspace_id".into(), json!(execution.workspace_id));
        return Err(error);
    }
    recorded(state, execution).ok_or_else(|| {
        missing(
            "that execution has no recorded Claude Code session: another agent, an agent_run turn or an earlier Hub version started it. Pass the Claude Code session ID instead",
        )
    })
}

/// The session ID `execution` was launched with.
pub(crate) fn recorded(state: &Registry, execution: &Execution) -> Option<String> {
    let plan = command_plan(state, execution)?;
    let command = &plan.services.get("command")?.command;
    session::launched(&command.arguments).map(str::to_owned)
}

/// Two terminals in one conversation would each miss the other's turns. This
/// includes one a person opened with `hub -w WORKSPACE -- claude --resume ID`.
fn check_idle(state: &Registry, workspace: &Workspace, id: &str) -> Result<()> {
    let holder = state
        .executions
        .executions
        .find_from(Tag::LiveWorkspace, &workspace.id, Bound::Unbounded)
        .map(|(_, execution)| execution)
        .find(|execution| recorded(state, execution).as_deref() == Some(id));
    let Some(holder) = holder else {
        return Ok(());
    };
    let mut error = Error::new(
        "agent_session_running",
        "a terminal still has that conversation open; continue there, or stop that execution before you resume",
    );
    error.context.insert("execution".into(), json!(holder.id));
    Err(error)
}

fn check_folder(profile: &UserConfigDir, workspace: &Workspace, id: &str) -> Result<()> {
    let folders = session::folders(profile, id).map_err(|error| {
        Error::io(
            "read Claude Code sessions in",
            &profile.settings_dir(),
            &error,
        )
    })?;
    if folders.is_empty() {
        return Err(missing(
            "Claude Code saved no conversation with that session ID, which also happens when the agent ended before its first turn. Start a new agent",
        ));
    }
    let resolved = |path: &Path| path.canonicalize().unwrap_or_else(|_| path.to_owned());
    let checkout = resolved(&workspace.checkout.path);
    if folders.iter().any(|folder| resolved(folder) == checkout) {
        return Ok(());
    }
    let mut error = Error::new(
        "agent_session_elsewhere",
        "that conversation belongs to another folder; resume it in the workspace of that folder, or start a new agent here",
    );
    error.context.insert("folders".into(), json!(folders));
    Err(error)
}

fn missing(message: &str) -> Error {
    Error::new("agent_session_missing", message)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hub_chooses_ids_claude_code_accepts() {
        let id = new_uuid().unwrap();
        assert!(session::is_id(&id), "{id}");
    }
}
