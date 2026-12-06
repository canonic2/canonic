//! Local CLI discovery for catalog-driven MCP setup defaults, without execution.
use super::{Context, Options, agents};
use crate::integrations::hosts;
use std::path::PathBuf;

/// Explicit selections and removal never infer intent from installed CLIs.
pub(super) fn defaults(context: &Context, options: &Options) -> Vec<String> {
    defaults_on_path(context, options, &search_path())
}

fn search_path() -> Vec<PathBuf> {
    std::env::var_os("PATH").map_or_default(|value| std::env::split_paths(&value).collect())
}

/// Catalog agents whose executables are on `PATH`, found without running them.
pub(crate) fn installed() -> Vec<String> {
    let search_path = search_path();
    detected(&search_path)
        .map(|host| host.id.to_owned())
        .collect()
}

fn detected(search_path: &[PathBuf]) -> impl Iterator<Item = &'static hosts::Surface> {
    hosts::SURFACES.iter().filter(move |host| {
        host.executables
            .iter()
            .any(|name| on_path(name, search_path))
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

/// Unix setup hosts use regular executable files, including symlink targets.
/// Other platforms remain manual until native executable rules are supplied.
fn on_path(name: &str, search_path: &[PathBuf]) -> bool {
    search_path.iter().any(|directory| {
        if !directory.is_absolute() {
            return false;
        }
        let path = directory.join(name);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            path.metadata().is_ok_and(|metadata| {
                metadata.is_file() && metadata.permissions().mode() & 0o111 != 0
            })
        }
        #[cfg(not(unix))]
        {
            let _ = path;
            false
        }
    })
}
