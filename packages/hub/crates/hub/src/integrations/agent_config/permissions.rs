//! Resolve Hub's layered intent before projecting it to a native host.
use super::{
    Error, Result,
    model::{Decision, DefaultDecision},
    resolve::Server,
};
use crate::integrations::hosts::Surface;
pub(super) use canonic_agent_kit::codex::{
    split_approvals as split_codex_approvals, with_approvals as with_codex_approvals,
};
use canonic_agent_kit::permissions::{self, Decision as Native, Policy, Rule};
use serde_json::Value;
pub(super) fn decision(server: &Server, tool: &str) -> Decision {
    server.permissions.tools.get(tool).map_or(
        match server.permissions.default.value {
            DefaultDecision::Ask => Decision::Ask,
            DefaultDecision::Allow => Decision::Allow,
            DefaultDecision::Deny => Decision::Deny,
        },
        |tool| tool.value,
    )
}

pub(super) fn project(
    server: &Server,
    host: &Surface,
    enabled: bool,
    entry: &mut Value,
) -> Result<Vec<Rule>> {
    let policy = Policy {
        alias: server.alias(host.id),
        exposure: server.exposure.value.tools.as_deref(),
        default: match server.permissions.default.value {
            DefaultDecision::Ask => Native::Ask,
            DefaultDecision::Allow => Native::Allow,
            DefaultDecision::Deny => Native::Deny,
        },
        tools: server
            .permissions
            .tools
            .iter()
            .map(|(name, tool)| {
                (
                    name.as_str(),
                    match tool.value {
                        Decision::Ask => Native::Ask,
                        Decision::Allow => Native::Allow,
                        Decision::Deny => Native::Deny,
                    },
                )
            })
            .collect(),
    };
    permissions::project(&policy, host, enabled, entry).map_err(|reason| {
        Error::CapabilityUnavailable(format!("{} on {}: {reason}", server.id, host.id))
    })
}
pub(super) fn codex_inherited(server: &str, project: &Value, user: &Value) -> Result<Vec<String>> {
    permissions::codex_inherited(server, project, user).map_err(Error::CapabilityUnavailable)
}
