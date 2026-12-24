//! A foreground turn prepared before its supervisor opens a connection.

use super::{
    AdapterConfig, Client, Integration, ProtocolStart, Reader, Result, Resume, Turn, error,
};
use crate::terminal::{self, Provider};
use serde_json::Value;
use std::path::PathBuf;

/// Optional inputs for one turn. Defaults to a fresh session with no model
/// override, usage measurement or added instructions.
#[derive(Default)]
pub struct LaunchOptions {
    pub model: Option<String>,
    /// The host must check ownership of the account, workspace and connection.
    pub resume: Option<Resume>,
    pub measure: bool,
    /// Sent separately from user input on Codex thread start or resume.
    pub codex_base_instructions: Option<String>,
}

/// Binds native arguments and the protocol handshake to the same integration
/// and model. The supervisor selects the executable, environment and transport.
pub struct Launch {
    protocol: AdapterConfig,
    prompt: String,
    options: LaunchOptions,
}

impl Integration {
    pub(crate) fn require_codex(self) -> Result<()> {
        if matches!(self, Self::Builtin(Provider::Codex)) {
            Ok(())
        } else {
            Err(error(
                "agent_capability",
                "Expected a Codex foreground turn",
            ))
        }
    }

    fn accepts(self, resume: &Resume) -> bool {
        match self {
            Self::Builtin(provider) => provider.supports_resume() && provider.id() == resume.kind,
            Self::Acp(config) => config.id == resume.kind,
        }
    }
}

impl Launch {
    /// Prepare the turn before starting the child.
    ///
    /// # Errors
    /// Rejects invalid prompt or model input, instructions for another
    /// protocol and continuations the selected integration cannot use.
    pub fn new(
        provider: impl Into<Integration>,
        prompt: impl Into<String>,
        options: LaunchOptions,
    ) -> Result<Self> {
        let provider = provider.into();
        let prompt = prompt.into();
        terminal::validate(options.model.as_deref(), Some(&prompt))?;
        if options.codex_base_instructions.is_some() {
            provider.require_codex()?;
        }
        if let Some(resume) = &options.resume
            && (!provider.accepts(resume) || resume.session.trim().is_empty())
        {
            return Err(error(
                "agent_relay_resume",
                "Invalid continuation for this agent",
            ));
        }
        Ok(Self {
            protocol: provider.protocol(),
            prompt,
            options,
        })
    }

    /// Native protocol arguments for the supervisor's command.
    #[must_use]
    pub fn arguments(&self) -> Vec<String> {
        self.protocol
            .launch_arguments(self.options.model.as_deref())
    }

    /// Bind the turn to the admitted execution and its actual checkout.
    /// Start the reader before writing the initialization frame.
    #[must_use]
    pub fn start(
        self,
        client: &Client<'_>,
        execution: String,
        checkout: PathBuf,
    ) -> (Turn, Reader, Value) {
        let (resume, preceding) = self
            .options
            .resume
            .map_or((None, None), |r| (Some(r.session), r.preceding));
        Turn::begin(
            self.protocol,
            client,
            execution,
            ProtocolStart {
                prompt: self.prompt,
                model: self.options.model,
                resume,
                preceding,
                checkout,
                measure: self.options.measure,
            },
            self.options.codex_base_instructions,
        )
    }
}
