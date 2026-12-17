//! Claude Code launch with the user's profile and Hub-reviewed configuration.

use super::attended_command;
use crate::{
    execution::process::sandbox,
    features::configuration::model::{Recipe, Sandbox},
    integrations::{
        agent_config::publication::checkout::{
            ClaudeServers, ClaudeUserConfigDir, claude_reviewed_servers, claude_user_config_dir,
        },
        mcp_project,
    },
    workspaces::{
        Error, Result,
        client::agent_terminal::TerminalSetup,
        model::{Registry, Workspace},
        project,
    },
};
use canonic_agent_kit::claude::{self, State};
use serde_json::{Map, Value, json};
use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
};

/// The profile or a Claude settings file stops a managed launch; an attended
/// session in the checkout is the way on.
const PROFILE_UNAVAILABLE: &str = "agent_claude_profile_unavailable";

/// The launch with reviewed settings for a managed checkout,
/// or `None` to launch Claude Code as usual.
pub(crate) fn prepare(
    root: &Path,
    state: &Registry,
    workspace: &Workspace,
    executable: &str,
) -> Result<Option<TerminalSetup>> {
    let operation = state
        .operations
        .get(&workspace.operation_id)
        .ok_or_else(|| {
            Error::new(
                "workspace_missing",
                "the workspace checkout record is no longer registered",
            )
        })?;
    let project = project::root_of(root).canonicalize()?;
    let checkout = workspace.checkout.path.canonicalize()?;
    if checkout == project
        || operation
            .arguments
            .as_ref()
            .is_none_or(|attach| attach.selection.is_none())
        || (workspace.gate_receipt.is_none() && workspace.git_receipt.is_none())
    {
        return Ok(None);
    }
    // The terminal runs with the project's environment and write guard.
    let recipe = crate::execution::coordination::command_recipe(workspace, None)?;
    let trust = trust_folder(workspace, &checkout);
    prepare_reviewed(&project, &checkout, trust.as_deref(), executable, &recipe)
        .map(Some)
        .map_err(|mut error| {
            if error.code == PROFILE_UNAVAILABLE {
                error.context.insert(
                    "next".into(),
                    json!({"command": attended_command(root, &workspace.id, executable)}),
                );
            }
            error
        })
}

fn prepare_reviewed(
    project: &Path,
    checkout: &Path,
    trust: Option<&Path>,
    executable: &str,
    recipe: &Recipe,
) -> Result<TerminalSetup> {
    // Hub reads rejections in the MCP host's profile. A
    // project environment that sets HOME or CLAUDE_CONFIG_DIR would start
    // Claude Code with another profile, which those decisions never covered.
    if let Some(key) = ["HOME", "CLAUDE_CONFIG_DIR"]
        .into_iter()
        .find(|key| recipe.env.contains_key(*key))
    {
        return Err(unavailable(format!(
            "The project environment sets {key}, which selects a Claude Code profile other than yours. Use an attended session"
        )));
    }
    let profile = claude_user_config_dir().map_err(|error| unavailable(error.to_string()))?;
    // Problems with the profile come first: reviewing setup again fixes none.
    if let Some(sandbox) = &recipe.sandbox {
        check_writable(sandbox, &profile)?;
    }
    let state = read_state(&profile)?;
    let mut rejected = profile_rejections(&profile, &state, project, checkout)?;
    // Without reliable settings, launching with just an empty approval list
    // would still activate the checkout's old approvals. Scope the fallback
    // to this session, with no project MCP, project settings or trust write.
    let review = workspace_rejections(checkout, &mut rejected)
        .ok()
        .and_then(|()| claude_reviewed_servers(project, checkout).ok());
    let Some(ClaudeServers {
        approved,
        mut withheld,
    }) = review
    else {
        let (program, arguments) = launch(
            executable,
            &profile,
            vec![
                "--setting-sources".into(),
                "user".into(),
                "--strict-mcp-config".into(),
                "--mcp-config".into(),
                r#"{"mcpServers":{}}"#.into(),
            ],
        )?;
        return Ok(TerminalSetup {
            program,
            arguments,
            codex_hook_review: false,
            launch_files: None,
            fallback: Some(super::super::permission_mode::Reason::PublicationUnavailable),
        });
    };
    let (refused, approved): (BTreeSet<_>, BTreeSet<_>) = approved
        .into_iter()
        .partition(|alias| rejected.contains(alias));
    withheld.extend(refused);
    // Claude Code loads the checkout's own configuration. Its session
    // settings carry the servers the user still approves, since Claude may
    // not count the checkout's own approvals.
    // They also disable every server Hub withholds: Claude does count the
    // approval Hub copied into the checkout at creation, and a disabled entry
    // outranks it. Without that, a server the user rejected at the project
    // root would still connect in an existing checkout.
    let files = tempfile::Builder::new()
        .prefix("hub-claude-config-")
        .tempdir()?;
    let settings = files.path().join("settings.json");
    crate::workspaces::storage::atomic(
        &settings,
        &serde_json::to_vec(&json!({
            "enabledMcpjsonServers": approved,
            "disabledMcpjsonServers": withheld,
        }))
        .map_err(std::io::Error::other)?,
    )?;
    let (program, arguments) = launch(
        executable,
        &profile,
        vec!["--settings".into(), utf8(&settings)?.to_owned()],
    )?;
    // Trust last, so a refused start records nothing.
    if let Some(folder) = trust {
        record_trust(&profile, &state, folder)?;
    }
    Ok(TerminalSetup {
        program,
        arguments,
        codex_hook_review: false,
        launch_files: Some(files),
        fallback: None,
    })
}

/// Refuse up front when the project's write guard would stop Claude Code
/// saving its profile. Launched anyway, Claude Code fails as it saves its
/// sign-in and state, which looks like a profile that was never set up.
fn check_writable(sandbox: &Sandbox, profile: &ClaudeUserConfigDir) -> Result<()> {
    let state = profile.state_dir();
    let (paths, entry) = match profile {
        ClaudeUserConfigDir::Home(_) => (
            vec![
                state.join(claude::STATE_FILE),
                state.join(claude::STATE_LOCK),
                profile.settings_dir(),
            ],
            "~/.claude*".to_owned(),
        ),
        ClaudeUserConfigDir::Override(directory) => {
            (vec![directory.clone()], utf8(directory)?.to_owned())
        }
    };
    // The terminal expands `~/` with the same HOME, since the project
    // environment may not set it.
    let home = std::env::var("HOME").unwrap_or_default();
    for path in &paths {
        if !sandbox::declares_writable(sandbox, &home, path)? {
            let mut error = unavailable(format!(
                "The project's write guard keeps Claude Code from saving your profile at {}. Add {entry} to sandbox.writable, or use an attended session",
                path.display(),
            ));
            error.context.insert("writable".into(), json!(entry));
            return Err(error);
        }
    }
    Ok(())
}

/// The program and arguments that start Claude Code with the user's profile.
/// The terminal environment omits `CLAUDE_CONFIG_DIR`, so a profile the MCP
/// host selected with it is passed on explicitly.
fn launch(
    executable: &str,
    profile: &ClaudeUserConfigDir,
    session: Vec<String>,
) -> Result<(String, Vec<String>)> {
    Ok(match profile {
        ClaudeUserConfigDir::Home(_) => (executable.to_owned(), session),
        ClaudeUserConfigDir::Override(directory) => (
            "/usr/bin/env".into(),
            [
                format!("CLAUDE_CONFIG_DIR={}", utf8(directory)?),
                executable.to_owned(),
            ]
            .into_iter()
            .chain(session)
            .collect(),
        ),
    })
}

/// The folder whose trust record Claude Code reads for the checkout's project
/// settings: the main repository for a Git worktree, the checkout itself
/// otherwise. `None` when Claude would key it some other way, as for a
/// repository whose Git folder is not named `.git` or can't be resolved;
/// Claude then asks.
///
/// A Git worktree's record covers its whole main repository, even when the
/// Hub project is a folder inside it: Claude's own dialog saves that same
/// record when the user answers it in the worktree.
fn trust_folder(workspace: &Workspace, checkout: &Path) -> Option<PathBuf> {
    let Some(git) = &workspace.git_receipt else {
        return Some(checkout.to_owned());
    };
    let common = git.common.path.canonicalize().ok()?;
    if common.file_name() != Some(".git".as_ref()) {
        return None;
    }
    common.parent().map(Path::to_owned)
}

/// Record Claude Code's trust for `folder`, the record its own trust dialog
/// saves, so an agent in a checkout Hub created starts work at once.
///
/// Only the folder's own record counts: a trusted parent folder spares the
/// dialog, but Claude Code 2.1.337 still ignores the checkout's project
/// settings, such as `permissions.allow`, without a record for the folder
/// itself. Agent Kit writes nothing, and takes no lock, when `seen`, the
/// profile as already read, has that record.
fn record_trust(profile: &ClaudeUserConfigDir, seen: &State, folder: &Path) -> Result<()> {
    let key = utf8(folder)?;
    claude::Profile::new(profile.state_dir())
        .record_trust(seen, key)
        .map(drop)
        .map_err(|error| {
            unavailable(format!(
                "Could not record Claude Code's trust for {key}: {error}"
            ))
        })
}

/// Remove the record the caller's Claude Code profile keeps for a deleted
/// checkout. It never touches another folder's record, such as the main
/// repository a Git worktree's trust is keyed on. Returns whether a record
/// was removed.
pub(crate) fn forget_checkout(checkout: &Path) -> Result<bool> {
    let profile = claude_user_config_dir().map_err(|error| unavailable(error.to_string()))?;
    claude::Profile::new(profile.state_dir())
        .forget_folder(utf8(checkout)?)
        .map_err(|error| unavailable(error.to_string()))
}

/// The MCP rejections the profile records for the project root and the
/// checkout.
///
/// Hub approves only servers the user reviewed with `hub setup` for
/// `project`, never one the user rejected in either folder.
fn profile_rejections(
    profile: &ClaudeUserConfigDir,
    state: &State,
    project: &Path,
    checkout: &Path,
) -> Result<BTreeSet<String>> {
    let mut denied = state
        .rejected_mcp_servers(&[utf8(project)?, utf8(checkout)?])
        .map_err(|error| unavailable(error.to_string()))?;
    if let Some(settings) = read_document(mcp_project::read(
        &profile.settings_dir(),
        Path::new("settings.json"),
    ))? {
        collect_rejections(&settings, &mut denied)?;
    }
    Ok(denied)
}

/// The MCP rejections in the checkout's Claude settings files. The project
/// root's apply through `claude_reviewed_servers`.
fn workspace_rejections(checkout: &Path, denied: &mut BTreeSet<String>) -> Result<()> {
    for name in [".claude/settings.json", ".claude/settings.local.json"] {
        if let Some(settings) = read_document(mcp_project::read(checkout, Path::new(name)))? {
            collect_rejections(&settings, denied)?;
        }
    }
    Ok(())
}

/// Read Claude's state file without modifying the profile.
fn read_state(profile: &ClaudeUserConfigDir) -> Result<State> {
    // Without its state file Claude Code starts onboarding.
    claude::Profile::new(profile.state_dir())
        .read()
        .map_err(|error| {
            unavailable(format!(
                "Could not read your Claude Code profile's decisions: {error}"
            ))
        })?
        .ok_or_else(|| {
            unavailable(format!(
                "Your Claude Code profile has no {} in {}. Sign in to Claude Code once, then retry",
                claude::STATE_FILE,
                profile.state_dir().display()
            ))
        })
}

/// A Claude settings file, which must be one JSON object.
fn read_document(read: anyhow::Result<Option<Vec<u8>>>) -> Result<Option<Map<String, Value>>> {
    read.map_err(|_| unavailable("Could not read your Claude MCP decisions"))?
        .map(|bytes| match serde_json::from_slice(&bytes) {
            Ok(Value::Object(settings)) => Ok(settings),
            _ => Err(unavailable("Malformed Claude MCP decisions")),
        })
        .transpose()
}

fn collect_rejections(settings: &Map<String, Value>, denied: &mut BTreeSet<String>) -> Result<()> {
    claude::collect_rejected_mcp_servers(settings, denied)
        .map_err(|error| unavailable(error.to_string()))
}

fn utf8(path: &Path) -> Result<&str> {
    path.to_str()
        .ok_or_else(|| unavailable("Claude workspace and profile paths must be UTF-8"))
}

fn unavailable(message: impl Into<String>) -> Error {
    Error::new(PROFILE_UNAVAILABLE, message)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn claude_launch_uses_the_users_own_profile() {
        let session = ["--settings", "/acme/settings.json"]
            .map(String::from)
            .to_vec();
        // The default profile keeps `.claude.json` in the home folder, and the
        // terminal inherits it through HOME.
        let default = ClaudeUserConfigDir::Home("/home/acme".into());
        assert_eq!(default.state_dir(), Path::new("/home/acme"));
        assert_eq!(default.settings_dir(), Path::new("/home/acme/.claude"));
        assert_eq!(
            launch("/bin/claude", &default, session.clone()).unwrap(),
            ("/bin/claude".into(), session.clone())
        );
        // A selected profile keeps both in its folder and is passed on, since
        // the terminal environment omits CLAUDE_CONFIG_DIR.
        let selected = ClaudeUserConfigDir::Override("/acme/claude".into());
        assert_eq!(selected.state_dir(), Path::new("/acme/claude"));
        assert_eq!(selected.settings_dir(), Path::new("/acme/claude"));
        let (program, arguments) = launch("/bin/claude", &selected, session).unwrap();
        assert_eq!(program, "/usr/bin/env");
        assert_eq!(
            arguments[..2],
            [
                "CLAUDE_CONFIG_DIR=/acme/claude".to_owned(),
                "/bin/claude".into()
            ]
        );
    }

    #[test]
    fn rejections_combine_the_state_file_and_the_profile_settings() {
        let profile = tempfile::tempdir().unwrap();
        let selected = ClaudeUserConfigDir::Override(profile.path().into());
        let (project, checkout) = (Path::new("/srv/acme"), Path::new("/srv/acme-feature"));
        fs::write(
            profile.path().join(claude::STATE_FILE),
            json!({"projects": {
                "/srv/acme": {"hasTrustDialogAccepted": false, "disabledMcpServers": ["acme-db"]},
                "/srv/acme-feature": {"disabledMcpjsonServers": ["acme-mail"]},
            }})
            .to_string(),
        )
        .unwrap();
        fs::write(
            profile.path().join("settings.json"),
            json!({"disabledMcpjsonServers": ["acme-tracker"]}).to_string(),
        )
        .unwrap();
        let state = read_state(&selected).unwrap();
        assert_eq!(
            profile_rejections(&selected, &state, project, checkout).unwrap(),
            BTreeSet::from(["acme-db", "acme-mail", "acme-tracker"].map(String::from))
        );
        fs::write(profile.path().join("settings.json"), "[]").unwrap();
        let error = profile_rejections(&selected, &state, project, checkout).unwrap_err();
        assert_eq!(error.code, PROFILE_UNAVAILABLE);
    }

    #[test]
    fn profile_problems_refuse_the_start_and_leave_the_file_alone() {
        let profile = tempfile::tempdir().unwrap();
        let selected = ClaudeUserConfigDir::Override(profile.path().into());
        // Without a state file Claude Code would start onboarding.
        let error = read_state(&selected).unwrap_err();
        assert_eq!(error.code, PROFILE_UNAVAILABLE);
        assert!(
            error.message.contains("Sign in to Claude Code once"),
            "{error:?}"
        );
        let config = profile.path().join(claude::STATE_FILE);
        let document = json!({"projects": {"/srv/acme-feature": true}}).to_string();
        fs::write(&config, &document).unwrap();
        let seen = read_state(&selected).unwrap();
        let error = record_trust(&selected, &seen, Path::new("/srv/acme-feature")).unwrap_err();
        assert_eq!(error.code, PROFILE_UNAVAILABLE);
        assert_eq!(fs::read_to_string(&config).unwrap(), document);
    }
}
