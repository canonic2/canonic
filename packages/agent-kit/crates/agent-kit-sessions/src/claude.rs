//! Claude Code account selection, command construction and login checks.
mod discovery;
mod isolated;
mod launch;
mod profile;
#[cfg(test)]
mod tests;
mod turn;

pub use isolated::IsolatedConversation;
pub use launch::{ClaudeOptions, ClaudeRequest, SystemPrompt};
pub use profile::{PendingProfile, ProfileError};
pub use turn::{ClaudeDecoder, Event, Turn};

use crate::{Connection, Error};
use serde_json::Value;
use std::{
    env,
    ffi::OsString,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::Mutex,
    time::Duration,
};
use tokio::{io::AsyncReadExt, time::timeout};

/// Server-owned executable and account. The CLI owns sign-in and refresh.
pub struct ClaudeCode {
    executable: PathBuf,
    connection: Connection,
    profile: Option<PathBuf>,
    vars: Vec<(&'static str, OsString)>,
    account: Mutex<Option<(String, String)>>,
}

impl ClaudeCode {
    /// Capture just the selected account's environment. Supply a trusted absolute path.
    ///
    /// # Errors
    /// Returns a configuration error for HTTP connections or missing cloud settings.
    pub fn new(connection: Connection, executable: &Path) -> Result<Self, Error> {
        if !executable.is_absolute() || !executable.is_file() {
            return Err(Error::Configuration);
        }
        Self::from_environment(connection, executable, |key| env::var_os(key))
    }

    fn from_environment(
        connection: Connection,
        executable: &Path,
        read: impl Fn(&str) -> Option<OsString>,
    ) -> Result<Self, Error> {
        let (flag, required, optional): (_, &[&str], &[&str]) = match connection {
            Connection::Claude => (None, &[], &["CLAUDE_CONFIG_DIR"]),
            Connection::Bedrock => (
                Some("CLAUDE_CODE_USE_BEDROCK"),
                &[],
                &[
                    "AWS_REGION",
                    "AWS_DEFAULT_REGION",
                    "AWS_PROFILE",
                    "AWS_ACCESS_KEY_ID",
                    "AWS_SECRET_ACCESS_KEY",
                    "AWS_SESSION_TOKEN",
                    "AWS_BEARER_TOKEN_BEDROCK",
                    "AWS_CONFIG_FILE",
                    "AWS_SHARED_CREDENTIALS_FILE",
                ],
            ),
            Connection::Vertex => (
                Some("CLAUDE_CODE_USE_VERTEX"),
                &["ANTHROPIC_VERTEX_PROJECT_ID", "CLOUD_ML_REGION"],
                &["GOOGLE_APPLICATION_CREDENTIALS", "GOOGLE_CLOUD_PROJECT"],
            ),
            Connection::Foundry => (
                Some("CLAUDE_CODE_USE_FOUNDRY"),
                &["ANTHROPIC_FOUNDRY_RESOURCE"],
                &[
                    "ANTHROPIC_FOUNDRY_API_KEY",
                    "ANTHROPIC_FOUNDRY_AUTH_TOKEN",
                    "AZURE_CLIENT_ID",
                    "AZURE_TENANT_ID",
                    "AZURE_CLIENT_SECRET",
                    "AZURE_CONFIG_DIR",
                ],
            ),
            _ => return Err(Error::Configuration),
        };
        let mut vars = vec![];
        if let Some(flag) = flag {
            vars.push((flag, "1".into()));
        }
        for &name in required {
            let value = read(name)
                .filter(|v| !v.is_empty())
                .ok_or(Error::Configuration)?;
            if !value
                .as_encoded_bytes()
                .iter()
                .all(|b| b.is_ascii_alphanumeric() || b"-_".contains(b))
            {
                return Err(Error::Configuration);
            }
            vars.push((name, value));
        }
        for &name in [
            "HOME",
            "PATH",
            "USER",
            "TMPDIR",
            "SystemRoot",
            "USERPROFILE",
            "APPDATA",
            "LOCALAPPDATA",
        ]
        .iter()
        .chain(optional)
        {
            if let Some(v) = read(name) {
                vars.push((name, v));
            }
        }
        Ok(Self {
            executable: executable.into(),
            connection,
            vars,
            profile: None,
            account: Mutex::new(None),
        })
    }

    /// Build a command with the selected profile and minimal environment, without
    /// CLI arguments or login checks. Keep it private. It may contain credentials.
    ///
    /// # Errors
    /// Rejects a private profile whose directory checks no longer pass.
    pub fn base_command(&self, dir: &Path) -> Result<tokio::process::Command, Error> {
        let mut cmd = if let Some(profile) = &self.profile {
            profile::validate(profile).map_err(|_| Error::Configuration)?;
            // Set the mask only in the child. No path is interpolated as shell code.
            let mut command = Command::new("/bin/sh");
            command
                .args(["-c", r#"umask 077 && exec "$@""#, "claude"])
                .arg(&self.executable);
            command
        } else {
            Command::new(&self.executable)
        };
        cmd.current_dir(dir)
            .env_clear()
            .envs(self.vars.iter().map(|(k, v)| (*k, v)))
            .env("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC", "1")
            .env("CLAUDE_CODE_DISABLE_AUTO_MEMORY", "1")
            .env("CLAUDE_CODE_MAX_RETRIES", "0")
            .env("CLAUDE_CODE_ENABLE_TELEMETRY", "0")
            .env("OTEL_LOGS_EXPORTER", "none")
            .env("OTEL_METRICS_EXPORTER", "none")
            .env("OTEL_TRACES_EXPORTER", "none")
            .env("OTEL_LOG_RAW_API_BODIES", "");
        let mut cmd = tokio::process::Command::from(cmd);
        cmd.kill_on_drop(true);
        Ok(cmd)
    }
    fn command(&self, dir: &Path) -> Result<tokio::process::Command, Error> {
        let mut cmd = self.base_command(dir)?;
        cmd.args(launch::RESTRICTED)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        Ok(cmd)
    }

    /// Ask the CLI for the active login type without reading account secrets.
    /// Cloud authentication happens on the first call.
    ///
    /// # Errors
    /// Rejects a missing login or a non-subscription identity on the Claude route.
    pub async fn check_login(&self) -> Result<(), Error> {
        if self.connection != Connection::Claude {
            return Ok(());
        }
        let dir = tempfile::tempdir().map_err(|_| Error::Process)?;
        let mut child = self
            .command(self.profile.as_deref().unwrap_or(dir.path()))?
            .args(["auth", "status", "--json"])
            .spawn()
            .map_err(|_| Error::Process)?;
        let mut buf = vec![];
        timeout(Duration::from_secs(15), async {
            child
                .stdout
                .take()
                .ok_or(Error::Process)?
                .take(65537)
                .read_to_end(&mut buf)
                .await
                .map_err(|_| Error::Process)?;
            if buf.len() > 65536 || !child.wait().await.map_err(|_| Error::Process)?.success() {
                return Err(Error::Login);
            }
            let info: Value = serde_json::from_slice(&buf).map_err(|_| Error::Login)?;
            if info["loggedIn"] != true
                || info["authMethod"] != "claude.ai"
                || info["apiProvider"] != "firstParty"
                || !info["subscriptionType"].is_string()
            {
                return Err(Error::Login);
            }
            // Bind this runner to its first validated infrastructure login.
            // Never continue a conversation after an operator switches account.
            // Identity stays in memory and is never included in errors/events.
            let email = info["email"]
                .as_str()
                .filter(|s| !s.is_empty())
                .ok_or(Error::Login)?;
            let organization = info["orgId"]
                .as_str()
                .filter(|s| !s.is_empty())
                .ok_or(Error::Login)?;
            let identity = (email.to_owned(), organization.to_owned());
            let mut account = self.account.lock().map_err(|_| Error::Login)?;
            if account.as_ref().is_some_and(|bound| bound != &identity) {
                return Err(Error::Login);
            }
            *account = Some(identity);
            Ok(())
        })
        .await
        .map_err(|_| Error::Timeout)?
    }
}
