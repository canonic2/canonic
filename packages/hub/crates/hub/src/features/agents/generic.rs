//! Another CLI agent: a quoted Hub shell, with no invented agent syntax.

use super::{AgentAdapter, model::Capability};

pub(super) struct Generic;

impl AgentAdapter for Generic {
    fn id(&self) -> &'static str {
        "generic"
    }
    fn capabilities(&self, _connected: bool) -> super::model::Capabilities {
        let mut capabilities = super::capabilities::unsupported();
        capabilities.insert(
            "terminal_launch",
            Capability {
                status: "available",
                reason: "A Hub shell in the checkout, without invented agent syntax.",
            },
        );
        capabilities
    }
    fn client_names(&self) -> &'static [&'static str] {
        &[]
    }

    fn workspace_handoff_instructions(&self, selection: super::ProjectSelection) -> String {
        format!(
            "`{} -w PROJECT#WORKSPACE` opens a shell in the selected checkout. This adapter supplies no agent-specific launch or resume syntax. {}.",
            selection.command(),
            selection.condition()
        )
    }
}
