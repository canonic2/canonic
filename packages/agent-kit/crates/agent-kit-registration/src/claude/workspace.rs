//! Claude Code workspace launch mechanics. The embedding application authorizes
//! the checkout, reviews server identities and decides whether to grant trust.
use crate::claude::{self, State, UserConfigDir};
use crate::{Error, Result};
use serde_json::{Map, Value, json};
use std::{
    collections::BTreeSet,
    io::Write,
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
};

/// Aliases whose connection identities have already been reviewed by the caller.
#[derive(Debug, Default)]
pub struct Servers {
    pub approved: BTreeSet<String>,
    pub withheld: BTreeSet<String>,
}
impl Servers {
    /// Explicit disables override approvals copied into the checkout.
    #[must_use]
    pub fn settings(self, rejected: &BTreeSet<String>) -> Value {
        let Self {
            mut approved,
            mut withheld,
        } = self;
        withheld.extend(approved.intersection(rejected).cloned());
        approved.retain(|name| !withheld.contains(name));
        json!({"enabledMcpjsonServers":approved,"disabledMcpjsonServers":withheld})
    }
}

/// A private launch overlay. Retain `files` until the process exits.
/// With no review, project settings and project MCP servers are excluded.
pub struct LaunchSettings {
    checkout: PathBuf,
    pub arguments: Vec<String>,
    pub files: Option<tempfile::TempDir>,
}

impl LaunchSettings {
    /// The checkout whose native decisions were consulted.
    #[must_use]
    pub fn checkout(&self) -> &Path {
        &self.checkout
    }
}

/// Prepare reviewed MCP settings, honoring both profile and checkout rejections.
/// Never write workspace trust here. The caller decides if that is authorized.
///
/// # Errors
/// Returns an error when the private settings file cannot be prepared.
pub fn launch_settings<E>(
    checkout: &Path,
    mut rejected: BTreeSet<String>,
    read: impl FnMut(&Path, &Path) -> std::result::Result<Option<Vec<u8>>, E>,
    review: impl FnOnce() -> Option<Servers>,
) -> Result<LaunchSettings> {
    let Some(servers) = workspace_rejections(checkout, &mut rejected, read)
        .ok()
        .and_then(|()| review())
    else {
        return Ok(LaunchSettings {
            checkout: checkout.to_owned(),
            arguments: isolated_arguments(),
            files: None,
        });
    };
    let files = tempfile::Builder::new()
        .prefix("agent-claude-config-")
        .permissions(std::fs::Permissions::from_mode(0o700))
        .tempdir()?;
    let settings = files.path().join("settings.json");
    let contents =
        serde_json::to_vec(&servers.settings(&rejected)).map_err(std::io::Error::other)?;
    std::fs::File::options()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&settings)?
        .write_all(&contents)?;
    Ok(LaunchSettings {
        checkout: checkout.to_owned(),
        arguments: settings_arguments(&settings)?,
        files: Some(files),
    })
}

pub const PROFILE_ENV: [&str; 2] = ["HOME", "CLAUDE_CONFIG_DIR"];

/// Profile locations that a workspace write guard needs to allow.
///
/// # Errors
/// Returns an error if the selected profile path cannot be represented as UTF-8.
pub fn writable(profile: &UserConfigDir) -> Result<(Vec<PathBuf>, String)> {
    let state = profile.state_dir();
    let (paths, entry) = match profile {
        UserConfigDir::Home(_) => (
            vec![
                state.join(claude::STATE_FILE),
                state.join(claude::STATE_LOCK),
                profile.settings_dir(),
            ],
            "~/.claude*".to_owned(),
        ),
        UserConfigDir::Override(directory) => {
            (vec![directory.clone()], utf8(directory)?.to_owned())
        }
    };

    Ok((paths, entry))
}

/// When review is unavailable, exclude project settings and project MCP servers.
#[must_use]
pub fn isolated_arguments() -> Vec<String> {
    vec![
        "--setting-sources".into(),
        "user".into(),
        "--strict-mcp-config".into(),
        "--mcp-config".into(),
        r#"{"mcpServers":{}}"#.into(),
    ]
}
/// Build the session arguments for a private settings file.
///
/// # Errors
/// Returns an error for a non-UTF-8 settings path.
pub fn settings_arguments(path: &Path) -> Result<Vec<String>> {
    Ok(vec!["--settings".into(), utf8(path)?.to_owned()])
}
/// The program and arguments that start Claude Code with the user's profile.
/// The terminal environment omits `CLAUDE_CONFIG_DIR`, so a profile the MCP
/// host selected with it is passed on explicitly.
///
/// # Errors
/// Returns an error if the profile override cannot be represented as UTF-8.
pub fn launch(
    executable: &str,
    profile: &UserConfigDir,
    session: Vec<String>,
) -> Result<(String, Vec<String>)> {
    Ok(match profile {
        UserConfigDir::Home(_) => (executable.to_owned(), session),
        UserConfigDir::Override(directory) => (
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
/// project is a folder inside it: Claude's own dialog saves that same
/// record when the user answers it in the worktree.
pub fn trust_folder(checkout: &Path, git_common: Option<&Path>) -> Option<PathBuf> {
    let Some(git) = git_common else {
        return Some(checkout.to_owned());
    };
    let common = git.canonicalize().ok()?;
    if common.file_name() != Some(".git".as_ref()) {
        return None;
    }
    common.parent().map(Path::to_owned)
}

/// The MCP rejections the profile records for the project root and the
/// checkout.
///
/// # Errors
/// Returns an error for unreadable settings, malformed decisions or a non-UTF-8 folder path.
pub fn profile_rejections<E>(
    profile: &UserConfigDir,
    state: &State,
    project: &Path,
    checkout: &Path,
    read: impl FnOnce(&Path, &Path) -> std::result::Result<Option<Vec<u8>>, E>,
) -> Result<BTreeSet<String>> {
    let mut denied = state.rejected_mcp_servers(&[utf8(project)?, utf8(checkout)?])?;
    if let Some(settings) =
        read_document(read(&profile.settings_dir(), Path::new("settings.json")))?
    {
        claude::collect_rejected_mcp_servers(&settings, &mut denied)?;
    }
    Ok(denied)
}

/// Include the checkout's own Claude settings and local overrides.
///
/// # Errors
/// Returns an error if either settings file is unreadable or contains malformed decisions.
pub fn workspace_rejections<E>(
    checkout: &Path,
    denied: &mut BTreeSet<String>,
    mut read: impl FnMut(&Path, &Path) -> std::result::Result<Option<Vec<u8>>, E>,
) -> Result<()> {
    for name in [".claude/settings.json", ".claude/settings.local.json"] {
        if let Some(settings) = read_document(read(checkout, Path::new(name)))? {
            claude::collect_rejected_mcp_servers(&settings, denied)?;
        }
    }
    Ok(())
}

/// A Claude settings file, which must be one JSON object.
fn read_document<E>(
    read: std::result::Result<Option<Vec<u8>>, E>,
) -> Result<Option<Map<String, Value>>> {
    read.map_err(|_| Error::invalid("Could not read your Claude MCP decisions"))?
        .map(|bytes| match serde_json::from_slice(&bytes) {
            Ok(Value::Object(settings)) => Ok(settings),
            _ => Err(Error::invalid("Malformed Claude MCP decisions")),
        })
        .transpose()
}

fn utf8(path: &Path) -> Result<&str> {
    path.to_str()
        .ok_or_else(|| Error::invalid("Claude workspace and profile paths must be UTF-8"))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn claude_launch_uses_the_users_own_profile() {
        let session = ["--settings", "/acme/settings.json"]
            .map(String::from)
            .to_vec();
        // The default profile keeps `.claude.json` in the home folder, and the
        // terminal inherits it through HOME.
        let default = UserConfigDir::Home("/home/acme".into());
        assert_eq!(default.state_dir(), Path::new("/home/acme"));
        assert_eq!(default.settings_dir(), Path::new("/home/acme/.claude"));
        assert_eq!(
            launch("/bin/claude", &default, session.clone()).unwrap(),
            ("/bin/claude".into(), session.clone())
        );
        // A selected profile keeps both in its folder and is passed on, since
        // the terminal environment omits CLAUDE_CONFIG_DIR.
        let selected = UserConfigDir::Override("/acme/claude".into());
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
    fn previous_disables_outrank_inherited_settings() {
        let servers = Servers {
            approved: ["allowed", "rejected", "both"].map(String::from).into(),
            withheld: ["both", "changed"].map(String::from).into(),
        };
        let settings = servers.settings(&["rejected".to_string()].into());
        assert_eq!(
            settings,
            json!({"enabledMcpjsonServers":["allowed"],"disabledMcpjsonServers":["both","changed","rejected"]})
        );
    }
}
