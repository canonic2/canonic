//! Codex's connected-client identity, control-socket host and terminal syntax.

use super::{AgentAdapter, model::Capability};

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
    fn connect(&self, host: &str) -> crate::workspaces::Result<Box<dyn super::protocol::Backend>> {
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
            "After checkout readiness, offer `{command} -w PROJECT#WORKSPACE -- codex`, or `{command} -w PROJECT#WORKSPACE -- codex resume -C CHECKOUT SESSION_ID` only with verified session identity, quoting concrete values; {}; codex_tui.create_thread, codex_tui.fork_thread and codex_tui.create_worktree do not substitute for Hub workspace creation.",
            selection.condition()
        )
    }
}
