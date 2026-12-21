//! Codex's connected-client identity, control-socket host and terminal syntax.

#[cfg(all(unix, any(test, target_os = "macos")))]
use super::capabilities::PromptSyntax;
use super::{
    AgentAdapter,
    capabilities::shell,
    model::{Agent, Capability, Verification},
};
use crate::workspaces::Result;
use std::path::Path;

pub(super) struct Codex;

#[cfg(unix)]
pub(crate) mod bridge;
#[cfg(target_os = "macos")]
pub(crate) mod hook_review;
#[cfg(any(test, target_os = "macos"))]
pub(crate) mod terminal;
pub(crate) mod trust;

impl AgentAdapter for Codex {
    fn id(&self) -> &'static str {
        "codex"
    }

    #[cfg(unix)]
    fn connect(&self, host: &str) -> Result<Box<dyn super::protocol::Backend>> {
        Ok(Box::new(bridge::CodexHost::connect(host)?))
    }

    fn capabilities(&self, connected: bool) -> super::model::Capabilities {
        let mut capabilities = super::capabilities::unsupported();
        for name in ["terminal_launch", "terminal_resume"] {
            capabilities.insert(
                name,
                Capability {
                    status: "available",
                    reason: "Verified explicit-checkout terminal launch/resume syntax.",
                },
            );
        }
        capabilities.insert(
            "terminal_message",
            Capability {
                status: "available",
                reason: "A macOS terminal started by this MCP connection or by hub agent start receives a prompt only while Codex reports that it is idle; otherwise Hub refuses with agent_busy.",
            },
        );
        for name in ["inspect", "reconcile"] {
            capabilities.insert(
                name,
                Capability {
                    status: if connected { "available" } else { "unavailable" },
                    reason: "Requires an explicit local Codex control socket and a validated protocol response.",
                },
            );
        }
        for name in ["start", "turn_start", "turn_message", "archive"] {
            capabilities.insert(
                name,
                Capability {
                    status: "unverified",
                    reason: "The protocol adapter exists; live host environment, approvals and UI acceptance are not established.",
                },
            );
        }
        capabilities
    }

    fn client_names(&self) -> &'static [&'static str] {
        // Native MCP name: https://github.com/openai/codex/issues/36296
        &["codex", "codex-mcp-client"]
    }

    fn workspace_handoff_instructions(&self, selection: super::ProjectSelection) -> String {
        let command = selection.command();
        format!(
            "`{command} -w PROJECT#WORKSPACE -- codex` opens a new Codex session in the selected checkout. `{command} -w PROJECT#WORKSPACE -- codex resume -C CHECKOUT SESSION_ID` resumes the identified Codex session with CHECKOUT as its working root. MCP supplies no caller session ID. codex_tui.create_thread, codex_tui.fork_thread and codex_tui.create_worktree do not register Hub workspaces. {}.",
            selection.condition()
        )
    }

    fn uses_published_config(&self) -> bool {
        true
    }

    fn supports_detached_terminal(&self) -> bool {
        true
    }

    fn use_storage_temp(&self) -> bool {
        true
    }

    fn terminal_program(&self) -> Option<&'static str> {
        Some("codex")
    }

    fn terminal_model_flag(&self) -> Option<&'static str> {
        Some("--model=")
    }

    #[cfg(all(unix, any(test, target_os = "macos")))]
    fn terminal_prompt_syntax(&self) -> PromptSyntax {
        PromptSyntax::PositionalAfterSeparator
    }

    fn checkout_arguments(&self, root: &Path, checkout: &Path) -> Vec<String> {
        trust::launch_arguments(crate::workspaces::project::root_of(root), checkout)
    }

    fn terminal_command(
        &self,
        prefix: &str,
        root: &Path,
        checkout: &Path,
        agent: Option<&Agent>,
        model: Option<&str>,
    ) -> Result<String> {
        let mut codex = format!("{prefix} -- codex");
        for argument in self.checkout_arguments(root, checkout) {
            codex.push(' ');
            codex.push_str(&shell(&argument));
        }
        if let Some(record) = agent.filter(|a| a.verification == Verification::Verified) {
            codex = format!(
                "{codex} resume -C {} {}",
                shell(&record.checkout.path.to_string_lossy()),
                shell(&record.thread_id)
            );
        }
        if let Some(model) = model {
            codex.push_str(" --model ");
            codex.push_str(&shell(model));
        }
        Ok(codex)
    }

    #[cfg(target_os = "macos")]
    fn prepare_terminal(
        &self,
        root: &Path,
        _state: &crate::workspaces::model::Registry,
        workspace: &crate::workspaces::model::Workspace,
        program: String,
    ) -> Result<crate::workspaces::client::agent_terminal::TerminalSetup> {
        use crate::integrations::agent_config::publication::checkout::codex_hook_slots;
        let checkout = &workspace.checkout.path;
        // A manager from an earlier Hub refuses the hook check in a directory
        // workspace, so ask for it there only when Hub publishes hooks.
        let codex_hook_review = matches!(workspace.provider.as_str(), "gate" | "git")
            || codex_hook_slots(crate::workspaces::project::root_of(root), checkout)
                .map_or(true, |slots| !slots.published.is_empty());
        Ok(crate::workspaces::client::agent_terminal::TerminalSetup {
            program,
            // The hook check adds the folder trust itself.
            arguments: if codex_hook_review {
                Vec::new()
            } else {
                self.checkout_arguments(root, checkout)
            },
            codex_hook_review,
            launch_files: None,
            fallback: None,
        })
    }

    fn terminal_turn_observable(&self) -> bool {
        true
    }

    fn supports_relay(&self) -> bool {
        true
    }

    fn supports_relay_resume(&self) -> bool {
        true
    }

    fn reporting_agent(&self) -> Option<crate::features::reporting::Agent> {
        Some(crate::features::reporting::Agent::CODEX)
    }

    #[cfg(target_os = "macos")]
    fn relay_config(&self) -> Option<super::relay::AdapterConfig> {
        Some(super::relay::AdapterConfig::Codex)
    }
}
