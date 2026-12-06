//! Claude Code launch with the user's profile and Hub-reviewed configuration.

use super::attended_command;
use crate::{
    execution::process::sandbox,
    features::configuration::model::{Recipe, Sandbox},
    integrations::{
        agent_config::publication::checkout::{
            ClaudeServers, ClaudeUserConfigDir, claude_reviewed_servers, claude_user_config_dir,
            setup_action,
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
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

const CONFIG: &str = ".claude.json";
const CONFIG_LOCK: &str = ".claude.json.lock";
/// How long Claude Code's lock may go unrefreshed before Claude takes it over.
const LOCK_STALE: Duration = Duration::from_secs(10);
/// Past the stale window, so an abandoned lock is always taken over in time.
const LOCK_WAIT: Duration = Duration::from_secs(12);
/// Claude Code keeps per-project history in `.claude.json`, so a long-used
/// profile outgrows the project-file bound.
const CONFIG_LIMIT: u64 = 32 * 1024 * 1024;
/// The profile or a Claude settings file stops a managed launch; an attended
/// session in the checkout is the way on.
const PROFILE_UNAVAILABLE: &str = "agent_claude_profile_unavailable";
/// The checkout no longer matches what the user reviewed, so Hub can vouch
/// for none of its servers until the project's setup is reviewed again.
const SETUP_REVIEW_REQUIRED: &str = "agent_claude_setup_review_required";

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
    crate::execution::coordination::verify_checkout(workspace, operation)?;
    // The terminal runs with the project's environment and write guard.
    let recipe = crate::execution::coordination::command_recipe(workspace, None)?;
    let trust = trust_folder(workspace, &checkout);
    prepare_reviewed(&project, &checkout, trust.as_deref(), executable, &recipe)
        .map(Some)
        .map_err(|mut error| {
            let next = match error.code.as_str() {
                PROFILE_UNAVAILABLE => {
                    json!({"command": attended_command(root, &workspace.id, executable)})
                }
                SETUP_REVIEW_REQUIRED => setup_action(&project),
                _ => return error,
            };
            error.context.insert("next".into(), next);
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
    let document = config_document(profile.state_dir())?;
    let mut rejected = profile_rejections(&profile, &document, project, checkout)?;
    workspace_rejections(checkout, &mut rejected)?;
    // Without a current review Hub refuses rather than launching without its
    // approvals: the checkout still holds the approvals Hub copied at
    // creation, which Claude would count even after the user withdrew them
    // at the project root.
    let ClaudeServers {
        approved,
        mut withheld,
    } = claude_reviewed_servers(project, checkout)
        .map_err(|error| Error::new(SETUP_REVIEW_REQUIRED, error.to_string()))?;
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
        record_trust(&profile, &document, folder)?;
    }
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
                state.join(CONFIG_LOCK),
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
/// itself. Nothing is written, and the lock isn't taken, when `seen`, the
/// profile as already read, has that record.
fn record_trust(profile: &ClaudeUserConfigDir, seen: &Value, folder: &Path) -> Result<()> {
    let state = profile.state_dir();
    let key = utf8(folder)?;
    if trusted(seen, key)? {
        return Ok(());
    }
    let _lock = ConfigLock::acquire(&state.join(CONFIG_LOCK), LOCK_WAIT)?;
    // Read again under the lock: a running Claude Code may have saved since.
    let mut document = config_document(state)?;
    if trusted(&document, key)? {
        return Ok(());
    }
    let malformed = || unavailable("Malformed Claude project decisions");
    document
        .as_object_mut()
        .ok_or_else(malformed)?
        .entry("projects")
        .or_insert_with(|| json!({}))
        .as_object_mut()
        .ok_or_else(malformed)?
        .entry(key)
        .or_insert_with(|| json!({}))
        .as_object_mut()
        .ok_or_else(malformed)?
        .insert("hasTrustDialogAccepted".into(), Value::Bool(true));
    let config = state.join(CONFIG);
    replace_keeping_permissions(&config, &document).map_err(|error| {
        unavailable(format!(
            "Could not record Claude Code's trust for {key} in {}: {error}",
            config.display()
        ))
    })
}

/// Replace the user's file in one rename, with the permissions it had.
fn replace_keeping_permissions(path: &Path, document: &Value) -> std::io::Result<()> {
    use std::io::Write;
    // The bounded read already refuses a linked profile; a rename would also
    // replace the link with a copy, cutting it from its target.
    let metadata = std::fs::symlink_metadata(path)?;
    if !metadata.is_file() {
        return Err(std::io::Error::other("it is not a regular file"));
    }
    let bytes = serde_json::to_vec_pretty(document)?;
    // A larger file would refuse every later launch at the read bound.
    if bytes.len() as u64 > CONFIG_LIMIT {
        return Err(std::io::Error::other(format!(
            "it would grow past {} MiB",
            CONFIG_LIMIT / 1024 / 1024
        )));
    }
    let directory = path.parent().unwrap_or(Path::new("."));
    let mut next = tempfile::Builder::new()
        .prefix(".claude.json.hub-")
        .tempfile_in(directory)?;
    next.as_file().set_permissions(metadata.permissions())?;
    next.write_all(&bytes)?;
    next.as_file().sync_all()?;
    next.persist(path)?;
    std::fs::File::open(directory)?.sync_all()
}

fn trusted(document: &Value, key: &str) -> Result<bool> {
    Ok(project_settings(document, key)?
        .is_some_and(|settings| settings.get("hasTrustDialogAccepted") == Some(&Value::Bool(true))))
}

/// The profile's record for the folder `key`, which must be an object.
fn project_settings<'a>(document: &'a Value, key: &str) -> Result<Option<&'a Value>> {
    let Some(projects) = document.get("projects") else {
        return Ok(None);
    };
    let settings = projects
        .as_object()
        .ok_or_else(|| unavailable("Malformed Claude project decisions"))?
        .get(key);
    if settings.is_some_and(|settings| !settings.is_object()) {
        return Err(unavailable("Malformed Claude project decision"));
    }
    Ok(settings)
}

/// Claude Code's own lock on `.claude.json`: a folder, created atomically,
/// that every Claude Code process takes before it saves the file.
struct ConfigLock(PathBuf);

impl ConfigLock {
    /// Take the lock, waiting up to `wait` for the holder to finish.
    ///
    /// Claude Code refreshes its lock while it holds it, and takes over one
    /// left unrefreshed for `LOCK_STALE`, as from a process that was killed.
    /// Hub does the same, so an abandoned lock never blocks every later start.
    fn acquire(path: &Path, wait: Duration) -> Result<Self> {
        let deadline = Instant::now() + wait;
        loop {
            match std::fs::create_dir(path) {
                Ok(()) => return Ok(Self(path.to_owned())),
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                    let stale = std::fs::metadata(path)
                        .and_then(|lock| lock.modified())
                        .is_ok_and(|refreshed| {
                            refreshed.elapsed().is_ok_and(|age| age > LOCK_STALE)
                        });
                    if stale {
                        let _ = std::fs::remove_dir(path);
                        continue;
                    }
                    if Instant::now() >= deadline {
                        return Err(unavailable(format!(
                            "Claude Code is saving your profile and holds {}. Retry once it has saved",
                            path.display()
                        )));
                    }
                    std::thread::sleep(Duration::from_millis(50));
                }
                Err(error) => {
                    return Err(unavailable(format!(
                        "Could not lock your Claude Code profile at {}: {error}",
                        path.display()
                    )));
                }
            }
        }
    }
}

impl Drop for ConfigLock {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir(&self.0);
    }
}

/// The MCP rejections the profile records for the project root and the
/// checkout.
///
/// Hub approves only servers the user reviewed with `hub setup` for
/// `project`, never one the user rejected in either folder.
fn profile_rejections(
    profile: &ClaudeUserConfigDir,
    state: &Value,
    project: &Path,
    checkout: &Path,
) -> Result<BTreeSet<String>> {
    let mut denied = BTreeSet::new();
    collect_rejections(state, &mut denied)?;
    let decision = |folder: &Path| project_settings(state, utf8(folder)?);
    for settings in [decision(project)?, decision(checkout)?]
        .into_iter()
        .flatten()
    {
        collect_rejections(settings, &mut denied)?;
    }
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

/// Read Claude's recorded decisions without modifying the profile.
fn config_document(state: &Path) -> Result<Value> {
    // Without its state file Claude Code starts onboarding.
    read_document(mcp_project::read_bounded(
        state,
        Path::new(CONFIG),
        CONFIG_LIMIT,
    ))?
    .ok_or_else(|| {
        unavailable(format!(
            "Your Claude Code profile has no {CONFIG} in {}. Sign in to Claude Code once, then retry",
            state.display()
        ))
    })
}

fn read_document(read: anyhow::Result<Option<Vec<u8>>>) -> Result<Option<Value>> {
    read.map_err(|_| unavailable("Could not read your Claude MCP decisions"))?
        .as_deref()
        .map(parse)
        .transpose()
}

fn parse(bytes: &[u8]) -> Result<Value> {
    serde_json::from_slice::<Value>(bytes)
        .ok()
        .filter(Value::is_object)
        .ok_or_else(|| unavailable("Malformed Claude MCP decisions"))
}

fn collect_rejections(value: &Value, denied: &mut BTreeSet<String>) -> Result<()> {
    for key in ["disabledMcpjsonServers", "disabledMcpServers"] {
        let Some(aliases) = value.get(key) else {
            continue;
        };
        let malformed = || unavailable("Malformed Claude MCP rejection list");
        for alias in aliases.as_array().ok_or_else(malformed)? {
            denied.insert(alias.as_str().ok_or_else(malformed)?.into());
        }
    }
    Ok(())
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
    fn rejections_apply_whatever_either_folders_trust() {
        let profile = tempfile::tempdir().unwrap();
        let selected = ClaudeUserConfigDir::Override(profile.path().into());
        let (project, checkout) = (Path::new("/srv/acme"), Path::new("/srv/acme-feature"));
        let write = |projects: Value| {
            fs::write(
                profile.path().join(CONFIG),
                json!({"projects": projects}).to_string(),
            )
            .unwrap();
        };
        let rejections = || {
            let state = config_document(profile.path()).unwrap();
            profile_rejections(&selected, &state, project, checkout)
        };
        // Claude records the new checkout as untrusted before any dialog, and
        // the project may be trusted only through a parent folder, or not at
        // all. The rejections apply whatever either folder's trust.
        for root in [
            json!({"hasTrustDialogAccepted": true, "disabledMcpServers": ["acme-db"]}),
            json!({"hasTrustDialogAccepted": false, "disabledMcpServers": ["acme-db"]}),
            json!({"disabledMcpServers": ["acme-db"]}),
        ] {
            write(json!({
                "/srv": {"hasTrustDialogAccepted": true},
                "/srv/acme": root,
                "/srv/acme-feature": {"hasTrustDialogAccepted": false, "disabledMcpjsonServers": ["acme-mail"]},
            }));
            assert_eq!(
                rejections().unwrap(),
                BTreeSet::from(["acme-db".to_owned(), "acme-mail".to_owned()])
            );
        }
        write(json!({"/srv": {"hasTrustDialogAccepted": true}}));
        assert!(rejections().unwrap().is_empty());
    }

    #[test]
    fn a_hub_checkout_gets_its_own_trust_record_once() {
        let profile = tempfile::tempdir().unwrap();
        let selected = ClaudeUserConfigDir::Override(profile.path().into());
        let config = profile.path().join(CONFIG);
        let checkout = Path::new("/srv/acme-feature");
        let record = || record_trust(&selected, &config_document(profile.path())?, checkout);
        // A trusted parent spares the dialog but not the project settings, so
        // the checkout still gets its own record. Everything else is kept.
        fs::write(
            &config,
            json!({
                "oauthAccount": {"emailAddress": "dev@example.com"},
                "projects": {
                    "/srv": {"hasTrustDialogAccepted": true},
                    "/srv/acme-feature": {"allowedTools": [], "hasTrustDialogAccepted": false},
                },
            })
            .to_string(),
        )
        .unwrap();
        record().unwrap();
        let saved: Value = serde_json::from_slice(&fs::read(&config).unwrap()).unwrap();
        assert_eq!(
            saved,
            json!({
                "oauthAccount": {"emailAddress": "dev@example.com"},
                "projects": {
                    "/srv": {"hasTrustDialogAccepted": true},
                    "/srv/acme-feature": {"allowedTools": [], "hasTrustDialogAccepted": true},
                },
            })
        );
        assert!(!profile.path().join(CONFIG_LOCK).exists());
        // Already trusted: the file is left as it is.
        let before = fs::read(&config).unwrap();
        record().unwrap();
        assert_eq!(fs::read(&config).unwrap(), before);
        // A profile with no projects yet gains the one record.
        fs::write(&config, json!({"numStartups": 3}).to_string()).unwrap();
        record().unwrap();
        let saved: Value = serde_json::from_slice(&fs::read(&config).unwrap()).unwrap();
        assert_eq!(
            saved,
            json!({"numStartups": 3, "projects": {"/srv/acme-feature": {"hasTrustDialogAccepted": true}}})
        );
    }

    #[test]
    fn a_live_lock_is_waited_for_and_an_abandoned_one_taken_over() {
        let profile = tempfile::tempdir().unwrap();
        let lock = profile.path().join(CONFIG_LOCK);
        // A Claude Code save in progress: Hub waits, then refuses.
        fs::create_dir(&lock).unwrap();
        let error = ConfigLock::acquire(&lock, Duration::from_millis(100))
            .err()
            .unwrap();
        assert_eq!(error.code, PROFILE_UNAVAILABLE);
        assert!(lock.is_dir());
        // A lock nobody refreshed past the stale window was abandoned.
        let abandoned = std::time::SystemTime::now() - LOCK_STALE - Duration::from_secs(1);
        fs::File::open(&lock)
            .unwrap()
            .set_modified(abandoned)
            .unwrap();
        let held = ConfigLock::acquire(&lock, Duration::from_millis(100)).unwrap();
        drop(held);
        assert!(!lock.exists());
    }

    #[test]
    fn a_record_that_would_outgrow_the_read_bound_is_refused() {
        let profile = tempfile::tempdir().unwrap();
        let config = profile.path().join(CONFIG);
        // Compact and just inside the bound, the pretty-printed file is not.
        let history = "x".repeat(usize::try_from(CONFIG_LIMIT).unwrap() - 64);
        let document = json!({"history": history}).to_string();
        fs::write(&config, &document).unwrap();
        let selected = ClaudeUserConfigDir::Override(profile.path().into());
        let seen = config_document(profile.path()).unwrap();
        let error = record_trust(&selected, &seen, Path::new("/srv/acme-feature")).unwrap_err();
        assert_eq!(error.code, PROFILE_UNAVAILABLE);
        assert_eq!(fs::read_to_string(&config).unwrap(), document);
    }

    #[test]
    fn a_malformed_trust_record_is_never_overwritten() {
        let profile = tempfile::tempdir().unwrap();
        let selected = ClaudeUserConfigDir::Override(profile.path().into());
        let config = profile.path().join(CONFIG);
        let document = json!({"projects": {"/srv/acme-feature": true}}).to_string();
        fs::write(&config, &document).unwrap();
        let seen = config_document(profile.path()).unwrap();
        let error = record_trust(&selected, &seen, Path::new("/srv/acme-feature")).unwrap_err();
        assert_eq!(error.code, PROFILE_UNAVAILABLE);
        assert_eq!(fs::read_to_string(&config).unwrap(), document);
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
        let state = config_document(home.path()).unwrap();
        assert_eq!(state["history"].as_str().map(str::len), Some(history.len()));
    }
}
