//! First-class adapters for ACP-speaking CLIs (Gemini CLI, Antigravity CLI,
//! GitHub Copilot CLI and OpenCode): interactive terminal launch, handoff and
//! foreground relay.

#[cfg(all(unix, any(test, target_os = "macos")))]
use super::capabilities::PromptSyntax;
use super::{AgentAdapter, model::Capability};
use crate::features::reporting::Agent as ReportingAgent;

pub(super) struct AcpAdapter {
    id: &'static str,
    display_name: &'static str,
    program: &'static str,
    #[cfg(all(unix, any(test, target_os = "macos")))]
    prompt_flag: &'static str,
    client_names: &'static [&'static str],
    reporting_agent: ReportingAgent,
    #[cfg(target_os = "macos")]
    relay: super::relay::AcpConfig,
}

pub(super) const GEMINI: AcpAdapter = AcpAdapter {
    id: "gemini",
    display_name: "Gemini CLI",
    program: "gemini",
    #[cfg(all(unix, any(test, target_os = "macos")))]
    prompt_flag: "--prompt-interactive=",
    client_names: &["gemini-cli", "gemini"],
    reporting_agent: ReportingAgent::GEMINI,
    #[cfg(target_os = "macos")]
    relay: super::relay::AcpConfig::gemini(),
};

pub(super) const AGY: AcpAdapter = AcpAdapter {
    id: "agy",
    display_name: "Antigravity CLI",
    program: "agy",
    #[cfg(all(unix, any(test, target_os = "macos")))]
    prompt_flag: "--prompt-interactive=",
    client_names: &["antigravity", "antigravity-cli", "agy"],
    reporting_agent: ReportingAgent::AGY,
    #[cfg(target_os = "macos")]
    relay: super::relay::AcpConfig::agy(),
};

pub(super) const COPILOT_CLI: AcpAdapter = AcpAdapter {
    id: "copilot-cli",
    display_name: "GitHub Copilot CLI",
    program: "copilot",
    #[cfg(all(unix, any(test, target_os = "macos")))]
    prompt_flag: "--interactive=",
    client_names: &["copilot-cli", "github-copilot-cli"],
    reporting_agent: ReportingAgent::COPILOT_CLI,
    #[cfg(target_os = "macos")]
    relay: super::relay::AcpConfig::copilot_cli(),
};

pub(super) const OPENCODE: AcpAdapter = AcpAdapter {
    id: "opencode",
    display_name: "OpenCode",
    program: "opencode",
    #[cfg(all(unix, any(test, target_os = "macos")))]
    prompt_flag: "--prompt=",
    client_names: &["opencode"],
    reporting_agent: ReportingAgent::OPENCODE,
    #[cfg(target_os = "macos")]
    relay: super::relay::AcpConfig::opencode(),
};

impl AgentAdapter for AcpAdapter {
    fn id(&self) -> &'static str {
        self.id
    }

    fn capabilities(&self, _connected: bool) -> super::model::Capabilities {
        let mut capabilities = super::capabilities::unsupported();
        capabilities.insert(
            "terminal_launch",
            Capability {
                status: "available",
                reason: "Verified fresh-session terminal launch syntax.",
            },
        );
        capabilities
    }

    fn client_names(&self) -> &'static [&'static str] {
        self.client_names
    }

    fn workspace_handoff_instructions(&self, selection: super::ProjectSelection) -> String {
        format!(
            "After checkout readiness, offer `{} -w PROJECT#WORKSPACE -- {}` with concrete shell-quoted values; {}; Hub receives no {} thread ID, so offer a fresh terminal session rather than inventing resume identity.",
            selection.command(),
            self.program,
            selection.condition(),
            self.display_name,
        )
    }

    fn requires_published_config(&self) -> bool {
        true
    }

    fn supports_detached_terminal(&self) -> bool {
        true
    }

    fn terminal_program(&self) -> Option<&'static str> {
        Some(self.program)
    }

    fn terminal_model_flag(&self) -> Option<&'static str> {
        Some("--model=")
    }

    #[cfg(all(unix, any(test, target_os = "macos")))]
    fn terminal_prompt_syntax(&self) -> PromptSyntax {
        PromptSyntax::FlagEquals(self.prompt_flag)
    }

    fn supports_relay(&self) -> bool {
        true
    }

    fn supports_relay_resume(&self) -> bool {
        true
    }

    fn reporting_agent(&self) -> Option<ReportingAgent> {
        Some(self.reporting_agent)
    }

    #[cfg(target_os = "macos")]
    fn relay_config(&self) -> Option<super::relay::AdapterConfig> {
        Some(super::relay::AdapterConfig::Acp(self.relay))
    }
}
