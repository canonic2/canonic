//! Unix-owned launches. A trusted absolute executable and checkout are explicit.
//! No ambient credentials or native trust changes are added.
mod command;
mod foreground;
mod terminal;

use super::{Integration, Provider, Result};
use crate::relay::error;
pub use command::CommandTask;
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
    text_limit: usize,
    arguments: Vec<OsString>,
    acp_setup: Option<std::sync::Arc<crate::acp::Setup>>,
    claude_inputs: Option<crate::relay::ClaudeInputs>,
    codex_instructions: Option<String>,
    codex_inputs: Option<crate::relay::CodexInputs>,
    codex_scopes: Option<Vec<crate::codex::approvals::Scope>>,
    codex_model: Option<crate::codex::models::Selection>,
    codex_workspace: Option<crate::codex::workspace::Controls>,
    executable: PathBuf,
    checkout: PathBuf,
    environment: BTreeMap<OsString, OsString>,
    model: Option<String>,
    settings: Option<std::sync::Arc<crate::claude::workspace::LaunchSettings>>,
}

impl Agent {
    /// Limit retained answer text for this turn and its continuations.
    /// The default is 64 KiB. Zero retains no answer text.
    #[must_use]
    pub fn text_limit(mut self, bytes: usize) -> Self {
        self.text_limit = bytes;
        self
    }

    #[must_use]
    pub fn new(
        provider: impl Into<Integration>,
        executable: impl Into<PathBuf>,
        checkout: impl Into<PathBuf>,
    ) -> Self {
        Self {
            provider: provider.into(),
            monitor: None,
            text_limit: crate::relay::DEFAULT_TEXT_BYTES,
            arguments: Vec::new(),
            acp_setup: None,
            claude_inputs: None,
            codex_instructions: None,
            codex_inputs: None,
            codex_scopes: None,
            codex_model: None,
            codex_workspace: None,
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

    /// Apply reviewed session options to the first ACP turn and follow-ups.
    ///
    /// # Errors
    /// Requires an ACP provider.
    pub fn acp_setup(
        mut self,
        setup: impl Into<std::sync::Arc<crate::acp::Setup>>,
    ) -> Result<Self> {
        self.provider.protocol().require_acp()?;
        self.acp_setup = Some(setup.into());
        Ok(self)
    }

    /// Offer Claude Code questions and plans on a foreground turn.
    ///
    /// # Errors
    /// Requires Claude Code.
    pub fn claude_inputs(mut self, inputs: crate::relay::ClaudeInputs) -> Result<Self> {
        if !matches!(self.provider, Integration::Builtin(Provider::Claude)) {
            return Err(error(
                "agent_capability",
                "Expected a Claude Code foreground turn",
            ));
        }
        self.claude_inputs = Some(inputs);
        Ok(self)
    }

    /// Offer selected Codex requests on foreground turns and continuations.
    ///
    /// # Errors
    /// Requires a Codex foreground provider.
    pub fn codex_inputs(mut self, inputs: crate::relay::CodexInputs) -> Result<Self> {
        self.provider.require_codex()?;
        self.codex_inputs = Some(inputs);
        Ok(self)
    }

    /// Offer the selected approval scopes on foreground turns and continuations.
    /// A choice must be made for each request.
    ///
    /// # Errors
    /// Requires a Codex provider.
    pub fn codex_approvals(mut self, scopes: &[crate::codex::approvals::Scope]) -> Result<Self> {
        self.provider.require_codex()?;
        self.codex_scopes = Some(scopes.to_vec());
        Ok(self)
    }

    /// Select native Codex controls. Thread settings carry into continuations.
    /// A turn-specific speed override applies to the first turn only.
    ///
    /// # Errors
    /// Requires a Codex foreground provider. A conflicting explicit model
    /// is rejected before the process starts.
    pub fn codex_model(mut self, selection: crate::codex::models::Selection) -> Result<Self> {
        self.provider.require_codex()?;
        self.codex_model = Some(selection);
        Ok(self)
    }

    /// Choose thread permissions and additional inputs for the initial turn.
    ///
    /// # Errors
    /// Requires a Codex provider and skills from this checkout.
    pub fn codex_workspace(mut self, controls: crate::codex::workspace::Controls) -> Result<Self> {
        self.provider.require_codex()?;
        controls.check_checkout(&self.checkout)?;
        self.codex_workspace = Some(controls);
        Ok(self)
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
struct Owned(Option<Child>);

impl Owned {
    fn new(child: Child) -> Self {
        Self(Some(child))
    }

    fn try_wait(&mut self) -> std::io::Result<Option<std::process::ExitStatus>> {
        let Some(child) = &mut self.0 else {
            return Ok(None);
        };
        let status = child.try_wait()?;
        if status.is_some() {
            // The process ID may be reused once the leader has been reaped.
            self.0 = None;
        }
        Ok(status)
    }

    fn stop(&mut self) -> std::io::Result<()> {
        if let Some(child) = &mut self.0 {
            let pid = i32::try_from(child.id()).map_err(std::io::Error::other)?;
            killpg(Pid::from_raw(pid), Signal::SIGKILL).map_err(std::io::Error::from)?;
        }
        Ok(())
    }
}

impl Drop for Owned {
    fn drop(&mut self) {
        let stopped = self.stop().is_ok();
        if let Some(child) = &mut self.0 {
            if !stopped {
                let _ = child.kill();
            }
            let _ = child.wait();
        }
    }
}
