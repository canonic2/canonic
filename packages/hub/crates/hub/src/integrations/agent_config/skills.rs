//! Source capture and publication orchestration around the skill compiler.
mod adapters;
/// The bundled catalog is served by the native MCP server.
#[cfg(any(unix, windows))]
pub(crate) mod bundled;
pub(crate) mod capture;
mod projection;

use super::{Error, Result, model::Package};
pub(crate) use canonic_hub_skills::{Bundle, File, Skill, inventory, model, path_key, valid_id};
pub(crate) use projection::{outcomes, project, project_host};
use std::collections::BTreeMap;

pub(crate) fn invalid(id: &str, field: &str, message: &str) -> Error {
    canonic_hub_skills::invalid(id, field, message).into()
}

pub(crate) fn safe_path(path: &str) -> Result<()> {
    canonic_hub_skills::safe_path(path).map_err(Into::into)
}

pub(crate) fn resolve(
    shared: &BTreeMap<String, Bundle>,
    local: &BTreeMap<String, Bundle>,
    values: &BTreeMap<String, model::Values>,
    settings: &BTreeMap<String, model::Settings>,
    packages: &[Package],
    agents: &[String],
) -> Result<BTreeMap<String, Skill>> {
    let packages = packages
        .iter()
        .map(|package| package.name.clone())
        .collect::<Vec<_>>();
    let known_hosts = crate::integrations::hosts::SURFACES
        .iter()
        .map(|host| host.id.to_owned())
        .collect::<Vec<_>>();
    canonic_hub_skills::resolve(
        shared,
        local,
        values,
        settings,
        &packages,
        agents,
        &known_hosts,
    )
    .map_err(Into::into)
}

#[cfg(test)]
mod tests;
