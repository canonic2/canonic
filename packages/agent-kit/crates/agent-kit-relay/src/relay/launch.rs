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
    text_limit: usize,
    codex: super::codex::Options,
    acp: Option<std::sync::Arc<crate::acp::Setup>>,
}

impl AdapterConfig {
    pub(crate) fn require_acp(self) -> Result<()> {
        if matches!(self, Self::Acp(_) | Self::Antigravity { .. }) {
            Ok(())
        } else {
            Err(error("agent_capability", "Expected an ACP foreground turn"))
        }
    }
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
            text_limit: super::DEFAULT_TEXT_BYTES,
            codex: super::codex::Options::default(),
            acp: None,
        })
    }

    /// Set the maximum UTF-8 bytes to retain for the answer. Zero disables
    /// text capture. This does not alter protocol limits or frame monitors.
    #[must_use]
    pub fn text_limit(mut self, bytes: usize) -> Self {
        self.text_limit = bytes;
        self
    }

    /// Send supplied session options on an ACP new or load.
    ///
    /// # Errors
    /// Rejects non-ACP providers.
    pub fn acp_setup(
        mut self,
        setup: impl Into<std::sync::Arc<crate::acp::Setup>>,
    ) -> Result<Self> {
        self.protocol.require_acp()?;
        self.acp = Some(setup.into());
        Ok(self)
    }

    /// Relay native Antigravity multiple-choice questions as single-choice
    /// forms. By default a question is refused. No option is preselected.
    ///
    /// # Errors
    /// Requires the built-in Antigravity provider.
    pub fn antigravity_questions(mut self) -> Result<Self> {
        let AdapterConfig::Antigravity { questions, .. } = &mut self.protocol else {
            return Err(error(
                "agent_capability",
                "Expected an Antigravity foreground turn",
            ));
        };
        *questions = true;
        Ok(self)
    }

    /// Select Claude Code question and plan forms. Both are off by default.
    ///
    /// # Errors
    /// Rejects other protocols.
    pub fn claude_inputs(mut self, inputs: super::ClaudeInputs) -> Result<Self> {
        let AdapterConfig::Claude(current) = &mut self.protocol else {
            return Err(error(
                "agent_capability",
                "Expected a Claude Code foreground turn",
            ));
        };
        *current = inputs;
        Ok(self)
    }

    /// Choose additional native Codex requests to surface to this supervisor.
    /// Enabling a request never answers it.
    ///
    /// # Errors
    /// Rejects other protocols.
    pub fn codex_inputs(mut self, inputs: super::CodexInputs) -> Result<Self> {
        let AdapterConfig::Codex(current) = &mut self.protocol else {
            return Err(error(
                "agent_capability",
                "Expected a Codex foreground turn",
            ));
        };
        *current = inputs;
        Ok(self)
    }

    /// Require an explicit scope for recognized Codex approvals. Each scope
    /// is an available choice only. File requests also need `file_changes`.
    /// Other MCP questions and URL flows keep their original schemas.
    ///
    /// # Errors
    /// Rejects other protocols.
    pub fn codex_approvals(mut self, scopes: &[crate::codex::approvals::Scope]) -> Result<Self> {
        if !matches!(self.protocol, AdapterConfig::Codex(_)) {
            return Err(error(
                "agent_capability",
                "Expected a Codex foreground turn",
            ));
        }
        self.codex.scopes = Some(scopes.to_vec());
        Ok(self)
    }

    /// Choose a Codex model, configured provider and native controls.
    /// Preserve the caller's other launch settings.
    ///
    /// # Errors
    /// Rejects other protocols or a conflicting explicit model.
    pub fn codex_model(mut self, selection: crate::codex::models::Selection) -> Result<Self> {
        if !matches!(self.protocol, AdapterConfig::Codex(_))
            || self
                .options
                .model
                .as_deref()
                .is_some_and(|model| model != selection.model())
        {
            return Err(error("agent_capability", "Expected a matching Codex model"));
        }
        self.options.model = Some(selection.model().to_owned());
        self.codex.selection = Some(selection);
        Ok(self)
    }

    /// Use explicit thread permissions and one-turn skill inputs. The relay
    /// checks the listing directory before sending any thread parameters.
    ///
    /// # Errors
    /// Rejects other protocols.
    pub fn codex_workspace(mut self, controls: crate::codex::workspace::Controls) -> Result<Self> {
        if !matches!(self.protocol, AdapterConfig::Codex(_)) {
            return Err(error(
                "agent_capability",
                "Expected a Codex foreground turn",
            ));
        }
        self.codex.workspace = controls;
        Ok(self)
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
        let (mut turn, reader, init) = Turn::begin(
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
            self.codex,
            self.acp,
        );
        turn.text.limit = self.text_limit;
        (turn, reader, init)
    }
}
