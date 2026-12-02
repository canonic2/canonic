//! Native Claude profile for reviewed managed workspaces.

use super::{PROFILE_DIRECTORY, attended_command};
use crate::{
    integrations::{
        agent_config::publication::checkout::{
            claude_launch_servers, claude_user_config_dir, setup_action,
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
use serde_json::{Value, json};
use std::{
    collections::BTreeSet,
    fs::{self, DirBuilder},
    io::{self, Read},
    os::{
        fd::AsFd,
        unix::fs::{DirBuilderExt, MetadataExt},
    },
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};

const CONFIG: &str = ".claude.json";
const REVIEW_REQUIRED: &str = "agent_claude_profile_review_required";

/// The dedicated-profile launch for a reviewed managed checkout, or `None` to
/// launch Claude Code as usual.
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
    crate::execution::coordination::verify_checkout(workspace, operation)?;
    prepare_reviewed(
        root,
        &project,
        &checkout,
        workspace.git_receipt.is_some(),
        executable,
    )
    .map(Some)
    .map_err(|mut error| {
        if error.code == REVIEW_REQUIRED {
            let command = attended_command(root, &workspace.id, executable);
            error
                .context
                .insert("next".into(), json!({"command": command}));
        }
        error
    })
}

fn prepare_reviewed(
    root: &Path,
    project: &Path,
    checkout: &Path,
    git: bool,
    executable: &str,
) -> Result<TerminalSetup> {
    let servers = claude_launch_servers(project, checkout).map_err(|error| {
        let mut error = review(error.to_string());
        error
            .context
            .insert("project_setup".into(), setup_action(project));
        error
    })?;
    let profile = profile_path(root)?;
    let aliases: Vec<_> = servers.keys().cloned().collect();
    let files = tempfile::Builder::new()
        .prefix("hub-claude-mcp-")
        .tempdir()?;
    let config = files.path().join("mcp.json");
    crate::workspaces::storage::atomic(
        &config,
        &serde_json::to_vec(&json!({"mcpServers": servers})).map_err(std::io::Error::other)?,
    )?;
    let rejected = trust_and_rejections(&profile, project, checkout, git, executable)?;
    let settings = session_settings(&aliases, &rejected);
    let arguments = vec![
        format!("CLAUDE_CONFIG_DIR={}", utf8(&profile)?),
        executable.to_owned(),
        "--mcp-config".into(),
        utf8(&config)?.to_owned(),
        "--settings".into(),
        settings.to_string(),
    ];
    Ok(TerminalSetup {
        program: "/usr/bin/env".into(),
        arguments,
        codex_hook_review: false,
        launch_files: Some(files),
    })
}

fn profile_path(root: &Path) -> Result<PathBuf> {
    let profile = root.join(PROFILE_DIRECTORY);
    crate::workspaces::storage::directory(&profile)?;
    Ok(profile)
}

fn trust_and_rejections(
    profile: &Path,
    project: &Path,
    checkout: &Path,
    git: bool,
    executable: &str,
) -> Result<BTreeSet<String>> {
    // The supported native build takes this lock for every profile write. In an
    // occupied directory Hub does not take over the native writer's lease.
    verified_lock_version(executable, profile)?;
    let _lock = ProfileLock::acquire(profile)?;
    let mut state = document(profile, CONFIG)?.unwrap_or_else(|| json!({}));
    let mut denied = BTreeSet::new();
    collect_rejections(&state, &mut denied)?;
    let projects = state
        .as_object_mut()
        .expect("validated profile document")
        .entry("projects")
        .or_insert_with(|| json!({}));
    let projects = projects
        .as_object_mut()
        .ok_or_else(|| review("Malformed Claude project decisions"))?;
    let mut changed = false;
    // Claude also uses the main checkout's settings for a linked Git worktree.
    let git_main = git.then_some(project);
    for folder in git_main.into_iter().chain([checkout]) {
        let settings = projects.entry(utf8(folder)?).or_insert_with(|| json!({}));
        collect_rejections(settings, &mut denied)?;
        let settings = settings
            .as_object_mut()
            .ok_or_else(|| review("Malformed Claude project decision"))?;
        match settings.get("hasTrustDialogAccepted") {
            Some(Value::Bool(true)) => {}
            None => {
                settings.insert("hasTrustDialogAccepted".into(), Value::Bool(true));
                changed = true;
            }
            Some(_) => {
                return Err(review(
                    "The dedicated Claude profile already requires an attended trust decision for this workspace",
                ));
            }
        }
    }
    let regular_profile = claude_user_config_dir().map_err(|error| review(error.to_string()))?;
    // Carry explicit rejections across profile and Git settings boundaries.
    // The session registration otherwise replaces the native server alias.
    let local_settings = ".claude/settings.local.json";
    for (dir, name) in [
        (profile, "settings.json"),
        (regular_profile.as_path(), "settings.json"),
        (checkout, ".claude/settings.json"),
        (checkout, local_settings),
    ]
    .into_iter()
    .chain(git_main.map(|main| (main, local_settings)))
    {
        if let Some(settings) = document(dir, name)? {
            collect_rejections(&settings, &mut denied)?;
        }
    }
    if changed {
        let bytes = serde_json::to_vec(&state).map_err(std::io::Error::other)?;
        mcp_project::publish(profile, Path::new(CONFIG), &bytes, true).map_err(|_| {
            review("Could not record workspace trust in the dedicated Claude profile")
        })?;
    }
    Ok(denied)
}

fn document(root: &Path, relative: &str) -> Result<Option<Value>> {
    mcp_project::read(root, Path::new(relative))
        .map_err(|_| review("Could not read Claude trust or MCP decisions"))?
        .map(|bytes| {
            let document: Value = serde_json::from_slice(&bytes)
                .map_err(|_| review("Malformed Claude trust or MCP decisions"))?;
            if !document.is_object() {
                return Err(review("Malformed Claude trust or MCP decisions"));
            }
            Ok(document)
        })
        .transpose()
}

fn collect_rejections(value: &Value, denied: &mut BTreeSet<String>) -> Result<()> {
    for key in ["disabledMcpjsonServers", "disabledMcpServers"] {
        let Some(aliases) = value.get(key) else {
            continue;
        };
        let malformed = || review("Malformed Claude MCP rejection list");
        for alias in aliases.as_array().ok_or_else(malformed)? {
            denied.insert(alias.as_str().ok_or_else(malformed)?.into());
        }
    }
    Ok(())
}

fn session_settings(aliases: &[String], rejected: &BTreeSet<String>) -> Value {
    let denied: Vec<_> = aliases
        .iter()
        .filter(|alias| rejected.contains(*alias))
        .map(|alias| json!({"serverName": alias}))
        .collect();
    json!({"disabledMcpjsonServers": aliases, "deniedMcpServers": denied})
}

fn verified_lock_version(executable: &str, profile: &Path) -> Result<()> {
    let mut child = Command::new(executable)
        .arg("--version")
        .env("CLAUDE_CONFIG_DIR", profile)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    let stdout = child.stdout.take().expect("piped version output");
    read_version(child, stdout, Duration::from_secs(3))
}

fn read_version(mut child: Child, mut stdout: impl Read + AsFd, timeout: Duration) -> Result<()> {
    use nix::fcntl::{FcntlArg, OFlag, fcntl};

    let result = (|| {
        // A launcher descendant can keep stdout open after the launcher exits.
        // Check the same deadline while collecting output and waiting for exit.
        let deadline = Instant::now() + timeout;
        fcntl(&stdout, FcntlArg::F_SETFL(OFlag::O_NONBLOCK)).map_err(io::Error::from)?;
        let mut output = [0; 256];
        let mut length = 0;
        let mut complete = false;
        while Instant::now() < deadline {
            if !complete {
                match stdout.read(&mut output[length..]) {
                    Ok(read) => {
                        length += read;
                        complete = read == 0 || length == output.len();
                    }
                    Err(error)
                        if matches!(
                            error.kind(),
                            io::ErrorKind::Interrupted | io::ErrorKind::WouldBlock
                        ) => {}
                    Err(error) => return Err(error.into()),
                }
            }
            if complete && let Some(status) = child.try_wait()? {
                let version = std::str::from_utf8(&output[..length]).map_err(io::Error::other)?;
                if status.success() && version.split_whitespace().next() == Some("2.1.334") {
                    return Ok(());
                }
                return Err(review(
                    "This Claude Code build has not been verified for unattended profile writes. Use an attended session",
                ));
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            std::thread::sleep(remaining.min(Duration::from_millis(20)));
        }
        Err(review(
            "Claude Code did not report its version. Use an attended session",
        ))
    })();
    if result.is_err() {
        let _ = child.kill();
        let _ = child.wait();
    }
    result
}

fn utf8(path: &Path) -> Result<&str> {
    path.to_str()
        .ok_or_else(|| review("Claude workspace and profile paths must be UTF-8"))
}

fn review(message: impl Into<String>) -> Error {
    Error::new(REVIEW_REQUIRED, message)
}

struct ProfileLock {
    path: PathBuf,
    identity: (u64, u64),
}

impl ProfileLock {
    fn acquire(profile: &Path) -> Result<Self> {
        let path = profile.join(".claude.json.lock");
        DirBuilder::new()
            .mode(0o700)
            .create(&path)
            .map_err(|cause| {
                // An old timestamp alone cannot establish that the owner stopped.
                let mut error = review(format!(
                    "Could not lock the dedicated Claude profile at {}: {cause}",
                    path.display(),
                ));
                error.context.insert("lock_path".into(), json!(path));
                error
            })?;
        let metadata = fs::symlink_metadata(&path)?;
        Ok(Self {
            path,
            identity: (metadata.dev(), metadata.ino()),
        })
    }
}

impl Drop for ProfileLock {
    fn drop(&mut self) {
        if fs::symlink_metadata(&self.path)
            .is_ok_and(|metadata| (metadata.dev(), metadata.ino()) == self.identity)
        {
            let _ = fs::remove_dir(&self.path);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn claude_profile_version_deadline_includes_output() {
        let (reader, writer) = std::io::pipe().unwrap();
        let mut launcher = Command::new("/bin/echo")
            .arg("2.1.334 (Claude Code)")
            .stdout(writer.try_clone().unwrap())
            .spawn()
            .unwrap();
        assert!(launcher.wait().unwrap().success());
        // Keep a writer alive after the launcher exits, like a child that
        // inherited its stdout. Release it if the probe ignores its deadline.
        std::thread::scope(|scope| {
            let (done, release) = std::sync::mpsc::channel();
            scope.spawn(move || {
                let _ = release.recv_timeout(Duration::from_secs(1));
                drop(writer);
            });
            let result = read_version(launcher, reader, Duration::from_millis(50));
            let _ = done.send(());
            let error = result.expect_err("version output outlived the probe deadline");
            assert!(
                error.message.contains("did not report its version"),
                "{error}"
            );
        });
    }

    #[test]
    fn claude_profile_preserves_rejections_only_for_shadowed_servers() {
        let aliases = ["reviewed".into(), "rejected".into(), "disabled".into()];
        let mut rejected = BTreeSet::new();
        collect_rejections(
            &json!({"disabledMcpjsonServers":["rejected","unrelated"]}),
            &mut rejected,
        )
        .unwrap();
        collect_rejections(&json!({"disabledMcpServers":["disabled"]}), &mut rejected).unwrap();
        assert_eq!(
            session_settings(&aliases, &rejected),
            json!({
                "disabledMcpjsonServers": aliases,
                "deniedMcpServers": [{"serverName":"rejected"}, {"serverName":"disabled"}]
            })
        );
        assert!(collect_rejections(&json!({"disabledMcpServers":true}), &mut rejected).is_err());
    }

    #[test]
    fn claude_profile_is_created_and_reused_in_private_hub_state() {
        let state = tempfile::tempdir().unwrap();
        let profile = profile_path(state.path()).unwrap();
        assert_eq!(profile, state.path().join("claude-profile"));
        assert_eq!(fs::metadata(&profile).unwrap().mode() & 0o777, 0o700);
        fs::write(profile.join(CONFIG), b"native state").unwrap();
        assert_eq!(profile_path(state.path()).unwrap(), profile);
        assert_eq!(fs::read(profile.join(CONFIG)).unwrap(), b"native state");
    }

    #[test]
    fn claude_profile_lock_does_not_take_over_an_active_writer() {
        let profile = tempfile::tempdir().unwrap();
        let first = ProfileLock::acquire(profile.path()).unwrap();
        assert!(ProfileLock::acquire(profile.path()).is_err());
        assert!(first.path.is_dir());
        drop(first);
        assert!(ProfileLock::acquire(profile.path()).is_ok());
    }
}
