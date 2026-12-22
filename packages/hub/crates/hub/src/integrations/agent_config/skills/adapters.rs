//! Bind reviewed Hub source paths to the native skill catalog.
use super::invalid;
use crate::integrations::agent_config::Result;
use crate::integrations::agent_config::layout::{Root, Scope};
use canonic_hub_skills::Adapter;
use std::{collections::BTreeMap, path::PathBuf};

fn scope(root: &Root) -> canonic_agent_kit::Scope {
    match root.scope {
        Scope::User => canonic_agent_kit::Scope::User,
        Scope::Project => canonic_agent_kit::Scope::Project,
    }
}
pub(super) fn readers(
    adapter: Adapter,
    root: &Root,
    homes: &BTreeMap<String, PathBuf>,
) -> Result<Vec<String>> {
    Ok(canonic_agent_kit::skills::readers(
        adapter,
        &root.path,
        scope(root),
        homes,
    )?)
}
pub(super) fn destination(
    adapter: Adapter,
    root: &Root,
    host: &str,
    homes: &BTreeMap<String, PathBuf>,
    binding: Option<&crate::integrations::agent_config::model::Package>,
) -> Result<PathBuf> {
    let binding = binding
        .map(|p| {
            crate::integrations::agent_config::model::relative_path(&p.path)
                .ok_or_else(|| invalid("package", "path", "invalid package path"))
        })
        .transpose()?;

    Ok(canonic_agent_kit::skills::destination(
        adapter,
        &root.path,
        scope(root),
        host,
        homes,
        binding.as_deref(),
    )?)
}
