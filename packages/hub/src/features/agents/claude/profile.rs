//! Unattended Claude Code launch in a reviewed managed workspace, with the
//! user's own Claude Code profile: its login, onboarding and settings.

use super::attended_command;
use crate::{
    execution::process::sandbox,
    features::configuration::model::{Recipe, Sandbox},
    integrations::{
        agent_config::publication::checkout::{
            ClaudeUserConfigDir, claude_launch_servers, claude_user_config_dir, setup_action,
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
/// Claude Code keeps per-project history in `.claude.json`, so a long-used
/// profile outgrows the project-file bound.
const CONFIG_LIMIT: u64 = 32 * 1024 * 1024;
const REVIEW_REQUIRED: &str = "agent_claude_profile_review_required";

/// The launch that records workspace trust for a reviewed managed checkout,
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
    crate::execution::coordination::verify_checkout(workspace, operation)?;
    // The terminal runs with the project's environment and write guard.
    let recipe = crate::execution::coordination::command_recipe(workspace, None)?;
    prepare_reviewed(
        &project,
        &checkout,
        workspace.git_receipt.is_some(),
        executable,
        &recipe,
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
    project: &Path,
    checkout: &Path,
    git: bool,
    executable: &str,
    recipe: &Recipe,
) -> Result<TerminalSetup> {
    // Hub records trust and reads rejections in the MCP host's profile. A
    // project environment that sets HOME or CLAUDE_CONFIG_DIR would start
    // Claude Code with another profile, which those decisions never covered.
    if let Some(key) = ["HOME", "CLAUDE_CONFIG_DIR"]
        .into_iter()
        .find(|key| recipe.env.contains_key(*key))
    {
        return Err(review(format!(
            "The project environment sets {key}, which selects a Claude Code profile other than yours. Use an attended session"
        )));
    }
    let servers = claude_launch_servers(project, checkout).map_err(|error| {
        let mut error = review(error.to_string());
        error
            .context
            .insert("project_setup".into(), setup_action(project));
        error
    })?;
    let profile = claude_user_config_dir().map_err(|error| review(error.to_string()))?;
    if let Some(sandbox) = &recipe.sandbox {
        check_writable(sandbox, &profile)?;
    }
    let aliases: Vec<_> = servers.keys().map(String::as_str).collect();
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
    let session = [
        "--mcp-config".into(),
        utf8(&config)?.to_owned(),
        "--settings".into(),
        settings.to_string(),
    ];
    let (program, arguments) = launch(executable, &profile, session)?;
    Ok(TerminalSetup {
        program,
        arguments,
        codex_hook_review: false,
        launch_files: Some(files),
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
                state.join(CONFIG),
                state.join(".claude.json.lock"),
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
            let mut error = review(format!(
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
    session: [String; 4],
) -> Result<(String, Vec<String>)> {
    Ok(match profile {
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
        ClaudeUserConfigDir::Home(_) => (executable.to_owned(), session.into()),
    })
}

fn trust_and_rejections(
    profile: &ClaudeUserConfigDir,
    project: &Path,
    checkout: &Path,
    git: bool,
    executable: &str,
) -> Result<BTreeSet<String>> {
    // The supported native build takes this lock for every write of its state
    // file. While another writer holds it, Hub does not take over its lease.
    verified_lock_version(executable)?;
    let state_dir = profile.state_dir();
    let _lock = ProfileLock::acquire(state_dir)?;
    let (original, mut state) = config_document(state_dir)?;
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
                    "Your Claude Code profile records a trust decision for this workspace that only an attended session can change",
                ));
            }
        }
    }
    // Carry explicit rejections across user and Git settings boundaries.
    // The session registration otherwise replaces the native server alias.
    let user_settings = profile.settings_dir();
    let local_settings = ".claude/settings.local.json";
    for (dir, name) in [
        (user_settings.as_path(), "settings.json"),
        (checkout, ".claude/settings.json"),
        (checkout, local_settings),
    ]
    .into_iter()
    .chain(git_main.map(|main| (main, local_settings)))
    {
        if let Some(settings) = read_document(mcp_project::read(dir, Path::new(name)))? {
            collect_rejections(&settings, &mut denied)?;
        }
    }
    if changed {
        let bytes = serde_json::to_vec(&state).map_err(std::io::Error::other)?;
        // The user's other Claude Code sessions write this file too, and a
        // build Hub has not verified may skip the lock. Publish only over the
        // exact bytes read above, so a write made since then is never lost.
        mcp_project::publish_replacing(
            state_dir,
            Path::new(CONFIG),
            &bytes,
            Some(&original),
            CONFIG_LIMIT,
        )
        .map_err(|_| {
            review(
                "Could not record workspace trust in your Claude Code profile. Retry agent_start",
            )
        })?;
    }
    Ok(denied)
}

/// The profile state file's bytes as read, and its document.
fn config_document(state: &Path) -> Result<(Vec<u8>, Value)> {
    let bytes = mcp_project::read_bounded(state, Path::new(CONFIG), CONFIG_LIMIT)
        .map_err(|_| review(UNREADABLE))?
        // Without its state file Claude Code starts onboarding. Hub never
        // creates one holding only trust, which would launch an agent that
        // asks the user to sign in.
        .ok_or_else(|| {
            review(format!(
                "Your Claude Code profile has no {CONFIG} in {}. Sign in to Claude Code once, then retry",
                state.display()
            ))
        })?;
    let document = parse(&bytes)?;
    Ok((bytes, document))
}

const UNREADABLE: &str = "Could not read Claude trust or MCP decisions";

fn read_document(read: anyhow::Result<Option<Vec<u8>>>) -> Result<Option<Value>> {
    read.map_err(|_| review(UNREADABLE))?
        .as_deref()
        .map(parse)
        .transpose()
}

fn parse(bytes: &[u8]) -> Result<Value> {
    serde_json::from_slice::<Value>(bytes)
        .ok()
        .filter(Value::is_object)
        .ok_or_else(|| review("Malformed Claude trust or MCP decisions"))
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

fn session_settings(aliases: &[&str], rejected: &BTreeSet<String>) -> Value {
    let denied: Vec<_> = aliases
        .iter()
        .copied()
        .filter(|alias| rejected.contains(*alias))
        .map(|alias| json!({"serverName": alias}))
        .collect();
    json!({"disabledMcpjsonServers": aliases, "deniedMcpServers": denied})
}

fn verified_lock_version(executable: &str) -> Result<()> {
    let mut child = Command::new(executable)
        .arg("--version")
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
        // A selected folder Claude Code never used has no sign-in, so an
        // agent launched there would start onboarding. Say so instead of
        // reporting a failed lock.
        if !profile.is_dir() {
            let mut error = review(format!(
                "The Claude Code profile folder {} does not exist. Start Claude Code once with this CLAUDE_CONFIG_DIR to sign in, then retry",
                profile.display(),
            ));
            error.context.insert("profile".into(), json!(profile));
            return Err(error);
        }
        let path = profile.join(".claude.json.lock");
        DirBuilder::new()
            .mode(0o700)
            .create(&path)
            .map_err(|cause| {
                // An old timestamp alone cannot establish that the owner stopped.
                let mut error = review(format!(
                    "Could not lock your Claude Code profile at {}: {cause}",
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
        let aliases = ["reviewed", "rejected", "disabled"];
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
    fn claude_launch_uses_the_users_own_profile() {
        let session = ["--mcp-config", "/acme/mcp.json", "--settings", "{}"].map(String::from);
        // The default profile keeps `.claude.json` in the home folder, and the
        // terminal inherits it through HOME.
        let default = ClaudeUserConfigDir::Home("/home/acme".into());
        assert_eq!(default.state_dir(), Path::new("/home/acme"));
        assert_eq!(default.settings_dir(), Path::new("/home/acme/.claude"));
        assert_eq!(
            launch("/bin/claude", &default, session.clone()).unwrap(),
            ("/bin/claude".into(), session.to_vec())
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
    fn claude_profile_trust_reads_a_long_used_state_file() {
        let home = tempfile::tempdir().unwrap();
        // Larger than the project-file bound, as a long-used profile becomes.
        let history = "x".repeat(2 * 1024 * 1024);
        fs::write(
            home.path().join(CONFIG),
            serde_json::to_vec(&json!({"history": history, "projects": {}})).unwrap(),
        )
        .unwrap();
        let (_, state) = config_document(home.path()).unwrap();
        assert_eq!(state["history"].as_str().map(str::len), Some(history.len()));
    }

    #[test]
    fn claude_profile_refuses_a_missing_selected_folder_by_name() {
        let parent = tempfile::tempdir().unwrap();
        let missing = parent.path().join("claude");
        let error = ProfileLock::acquire(&missing).err().unwrap();
        assert!(error.message.contains("does not exist"), "{error}");
        assert_eq!(error.context["profile"], json!(missing));
        assert!(!missing.exists());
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
