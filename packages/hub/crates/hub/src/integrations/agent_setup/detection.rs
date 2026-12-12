//! Local CLI discovery for catalog-driven MCP setup defaults, without execution.
#[cfg(test)]
use super::{Context, Options};
#[cfg(test)]
use std::path::PathBuf;

/// Catalog agents whose executables are on `PATH`, found without running them.
pub(crate) fn installed() -> Vec<String> {
    let search_path = canonic_agent_kit::search_path();
    canonic_agent_kit::SURFACES
        .iter()
        .filter(|host| {
            host.executables
                .iter()
                .any(|name| canonic_agent_kit::on_path(name, &search_path))
        })
        .map(|host| host.id.to_owned())
        .collect()
}

/// An explicit search path keeps discovery fixtures independent of the host.
#[cfg(test)]
pub(super) fn defaults_on_path(
    context: &Context,
    options: &Options,
    search_path: &[PathBuf],
) -> Vec<String> {
    canonic_agent_kit::discovery_defaults(context, &options.to_kit(), search_path)
}
