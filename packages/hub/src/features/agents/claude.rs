//! Claude Code's fresh-session terminal launch; thread identity is never inferred.

use super::{AgentAdapter, model::Capability};

pub(super) struct Claude;

impl AgentAdapter for Claude {
    fn id(&self) -> &'static str {
        "claude"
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
        &["claude-code"]
    }

    fn workspace_handoff_instructions(&self, selection: super::ProjectSelection) -> String {
        format!(
            "After checkout readiness, offer `{} -w PROJECT#WORKSPACE -- claude` with concrete shell-quoted values; {}; Hub receives no Claude Code thread ID, so offer a fresh terminal session rather than inventing resume identity.",
            selection.command(),
            selection.condition()
        )
    }
}
