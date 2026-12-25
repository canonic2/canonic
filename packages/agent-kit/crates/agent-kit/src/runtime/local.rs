//! Unix-owned launches. A trusted absolute executable and checkout are explicit.
//! No ambient credentials or native trust changes are added.
mod foreground;
mod terminal;

use super::{Integration, Provider, Result};
use crate::relay::error;
pub use foreground::{Continuation, Run, RunResult};
use nix::{
    sys::signal::{Signal, killpg},
    unistd::Pid,
};
use std::{
    collections::BTreeMap,
    ffi::OsString,
    path::PathBuf,
    process::{Child, Command},
};
pub use terminal::Terminal;

/// Launch configuration for a trusted coding CLI. The child starts with an
/// empty environment. Select its profile, PATH and other variables explicitly.
#[derive(Clone)]
pub struct Agent {
    provider: Integration,
    monitor: Option<crate::relay::Monitor>,
    arguments: Vec<OsString>,
    codex_instructions: Option<String>,
    executable: PathBuf,
    checkout: PathBuf,
    environment: BTreeMap<OsString, OsString>,
    model: Option<String>,
    settings: Option<std::sync::Arc<crate::claude::workspace::LaunchSettings>>,
}

impl Agent {
    #[must_use]
    pub fn new(
        provider: impl Into<Integration>,
        executable: impl Into<PathBuf>,
        checkout: impl Into<PathBuf>,
    ) -> Self {
        Self {
            provider: provider.into(),
            monitor: None,
            arguments: Vec::new(),
            codex_instructions: None,
            executable: executable.into(),
            checkout: checkout.into(),
            environment: BTreeMap::new(),
            model: None,
            settings: None,
        }
    }

    #[must_use]
    /// Observe private native frames from foreground turns and their continuations.
    pub fn monitor(mut self, monitor: crate::relay::Monitor) -> Self {
        self.monitor = Some(monitor);
        self
    }

    #[must_use]
    /// Add trusted native options after the selected provider's arguments.
    /// These also apply to continuations. Never pass untrusted input as options.
    pub fn args(mut self, arguments: impl IntoIterator<Item = impl Into<OsString>>) -> Self {
        self.arguments.extend(arguments.into_iter().map(Into::into));
        self
    }

    #[must_use]
    pub fn env(mut self, key: impl Into<OsString>, value: impl Into<OsString>) -> Self {
        self.environment.insert(key.into(), value.into());
        self
    }

    #[must_use]
    pub fn model(mut self, model: impl Into<String>) -> Self {
        self.model = Some(model.into());
        self
    }

    /// Supply base instructions to Codex app-server outside the user turn.
    ///
    /// # Errors
    /// Requires a Codex foreground provider.
    pub fn codex_base_instructions(mut self, instructions: impl Into<String>) -> Result<Self> {
        self.provider.require_codex()?;
        self.codex_instructions = Some(instructions.into());
        Ok(self)
    }

    /// Use an already reviewed Claude MCP overlay for this checkout. The
    /// application must select the same profile it reviewed when setting env.
    ///
    /// # Errors
    /// Rejects settings for a different provider or checkout.
    pub fn claude_settings(
        mut self,
        settings: crate::claude::workspace::LaunchSettings,
    ) -> Result<Self> {
        if !matches!(self.provider, Integration::Builtin(Provider::Claude))
            || self.checkout != settings.checkout()
        {
            return Err(error(
                "invocation",
                "Claude settings belong to a different launch",
            ));
        }
        self.settings = Some(std::sync::Arc::new(settings));
        Ok(self)
    }

    fn command(&self) -> Result<Command> {
        if !self.executable.is_absolute() || !self.checkout.is_absolute() {
            return Err(error(
                "invocation",
                "Select an absolute executable and checkout",
            ));
        }
        let mut command = Command::new(&self.executable);
        command
            .current_dir(&self.checkout)
            .env_clear()
            .envs(&self.environment);
        if let Some(settings) = &self.settings {
            command.args(&settings.arguments);
        }
        Ok(command)
    }
}

// The direct child may be busy draining output before accepting a large frame.
const WRITE_STALL: std::time::Duration = std::time::Duration::from_secs(5);

/// The process group leader remains unreaped until the last signal is sent.
/// This keeps cleanup scoped to this launch even after a spontaneous exit.
struct Owned(Child);

impl Drop for Owned {
    fn drop(&mut self) {
        if let Ok(pid) = i32::try_from(self.0.id())
            && killpg(Pid::from_raw(pid), Signal::SIGKILL).is_err()
        {
            let _ = self.0.kill();
        }
        let _ = self.0.wait();
    }
}
