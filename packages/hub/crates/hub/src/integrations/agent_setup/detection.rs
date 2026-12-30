//! Local CLI discovery for catalog-driven MCP setup defaults, without execution.
#[cfg(test)]
use super::{Context, Options};
#[cfg(test)]
use std::path::PathBuf;

/// Catalog agents whose executables are on `PATH`, found without running them.
pub(crate) fn installed() -> Vec<String> {
    let search_path = canonic_agent_kit::search_path();
    observations(&search_path)
        .filter(|(_, status)| status.is_ok())
        .map(|(host, _)| host.id.to_owned())
        .collect()
}

/// Keep the resolved path out of both the setup picker and doctor output.
pub(crate) fn observations(
    paths: &[std::path::PathBuf],
) -> impl Iterator<
    Item = (
        &'static canonic_agent_kit::hosts::Surface,
        Result<(), canonic_agent_kit::detection::Unavailable>,
    ),
> + '_ {
    canonic_agent_kit::hosts::SURFACES.iter().map(move |host| {
        (
            host,
            canonic_agent_kit::detection::locate(host.executables, paths).map(drop),
        )
    })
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
