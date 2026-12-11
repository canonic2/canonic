//! Local CLI discovery for catalog-driven MCP setup defaults, without execution.
use super::{Context, Options, agents};
use crate::integrations::hosts;
use std::path::PathBuf;

/// Explicit selections and removal never infer intent from installed CLIs.
pub(super) fn defaults(context: &Context, options: &Options) -> Vec<String> {
    defaults_on_path(context, options, &canonic_agent_kit::search_path())
}

/// Catalog agents whose executables are on `PATH`, found without running them.
pub(crate) fn installed() -> Vec<String> {
    let search_path = canonic_agent_kit::search_path();
    detected(&search_path)
        .map(|host| host.id.to_owned())
        .collect()
}

fn detected(search_path: &[PathBuf]) -> impl Iterator<Item = &'static hosts::Surface> {
    hosts::SURFACES.iter().filter(move |host| {
        host.executables
            .iter()
            .any(|name| canonic_agent_kit::on_path(name, search_path))
    })
}

/// An explicit search path keeps discovery fixtures independent of the host.
pub(super) fn defaults_on_path(
    context: &Context,
    options: &Options,
    search_path: &[PathBuf],
) -> Vec<String> {
    if options.remove || !options.agents.is_empty() {
        return options.agents.clone();
    }
    // In a Hub project, Hub publishes to each developer's agents.
    if agents::hub_definition_path(context, options.scope).is_ok() {
        return vec![agents::HUB.to_owned()];
    }
    detected(search_path)
        .filter(|host| {
            host.automatic_refusal(options.scope.into()).is_none()
                && agents::destination(context, host.id, options.scope).is_ok()
        })
        .map(|host| host.id.to_owned())
        .collect()
}
