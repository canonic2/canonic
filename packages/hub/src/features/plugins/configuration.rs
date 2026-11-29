//! Strict shared/private plugin selection; unrelated adapters remain independent.

use super::{files, model::valid_id};
use crate::workspaces::{Error, Result};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::Path;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Selection {
    pub(super) schema_version: u32,
    pub(super) plugin: String,
    pub(super) enabled: bool,
    pub(super) roots: Vec<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub(super) options: BTreeMap<String, String>,
}

pub(super) fn path(id: &str, local: bool) -> Result<String> {
    if !valid_id(id) {
        return Err(Error::new("plugin_unknown", "invalid workflow plugin ID"));
    }
    Ok(format!(
        ".hub/{}plugins/{id}.yml",
        if local { "local/" } else { "" }
    ))
}

fn read(root: &Path, id: &str, local: bool) -> Result<Option<Selection>> {
    let path = path(id, local)?;
    let Some(bytes) =
        crate::integrations::mcp_project::read(root, Path::new(&path)).map_err(files::io)?
    else {
        return Ok(None);
    };
    let selection: Selection = crate::integrations::agent_config::yaml::parse(&bytes, &path).map_err(|_| {
        Error::new(
            "plugin_configuration",
            "invalid plugin configuration; use schema_version, plugin, enabled, roots and declared options",
        )
    })?;
    validate(&selection, id)?;
    Ok(Some(selection))
}

pub(super) fn validate(selection: &Selection, id: &str) -> Result<()> {
    if selection.schema_version != 1
        || selection.plugin != id
        || selection.roots.is_empty()
        || selection.roots.len() > 16
    {
        return Err(Error::new(
            "plugin_configuration",
            "plugin configuration requires schema_version 1, matching plugin ID and 1–16 unique roots",
        ));
    }
    let mut roots = std::collections::BTreeSet::new();
    for root in &selection.roots {
        if !roots.insert(files::relative(root, true)?) {
            return Err(Error::new("plugin_configuration", "duplicate plugin root"));
        }
    }
    if !selection.options.is_empty() {
        super::adapter(id)?.validate_options(&selection.options)?;
    }
    Ok(())
}

pub(super) fn load(root: &Path, id: &str) -> Result<(Selection, &'static str)> {
    // Validate both layers, so a private override cannot conceal malformed shared intent.
    let shared = read(root, id, false)?;
    let local = read(root, id, true)?;
    Ok(if let Some(local) = local {
        (local, "local")
    } else if let Some(shared) = shared {
        (shared, "shared")
    } else {
        (absent(id), "absent")
    })
}

/// The disabled selection a plugin without a configuration file has.
fn absent(id: &str) -> Selection {
    Selection {
        schema_version: 1,
        plugin: id.into(),
        enabled: false,
        roots: vec![".".into()],
        options: BTreeMap::new(),
    }
}

#[cfg(test)]
pub(super) fn write(root: &Path, selection: &Selection, local: bool) -> Result<()> {
    validate(selection, &selection.plugin)?;
    let _lease = crate::integrations::mcp_project::lease(root).map_err(files::io)?;
    publish(root, selection, local)
}

fn publish(root: &Path, selection: &Selection, local: bool) -> Result<()> {
    let path = path(&selection.plugin, local)?;
    let bytes = serde_saphyr::to_string(selection)
        .map_err(|_| Error::new("plugin_configuration", "cannot encode plugin configuration"))?;
    crate::integrations::mcp_project::publish(root, Path::new(&path), bytes.as_bytes(), true)
        .map_err(files::io)
}

/// Resolve and mutate under one writer lease; shared writes never import private roots.
pub(super) fn configure(
    root: &Path,
    id: &str,
    enabled: bool,
    roots: &[String],
    local: bool,
    dry_run: bool,
    options: &[String],
) -> Result<Selection> {
    let _lease = if dry_run {
        None
    } else {
        Some(crate::integrations::mcp_project::lease(root).map_err(files::io)?)
    };
    let mut selection = if local {
        load(root, id)?.0
    } else {
        read(root, id, false)?.unwrap_or_else(|| absent(id))
    };
    selection.enabled = enabled;
    if !roots.is_empty() {
        selection.roots = roots.to_vec();
    }
    for option in options {
        let (key, value) = option
            .split_once('=')
            .ok_or_else(|| Error::new("plugin_configuration", "--option requires KEY=VALUE"))?;
        if key.len() > 64
            || value.len() > 4096
            || key.is_empty()
            || value.chars().any(char::is_control)
        {
            return Err(Error::new(
                "plugin_configuration",
                "plugin option exceeds its bounds",
            ));
        }
        selection.options.insert(key.into(), value.into());
    }
    validate(&selection, id)?;
    if !dry_run {
        publish(root, &selection, local)?;
    }
    Ok(selection)
}

pub(super) fn reset(root: &Path, id: &str) -> Result<()> {
    let path = path(id, true)?;
    let _lease = crate::integrations::mcp_project::lease(root).map_err(files::io)?;
    let path =
        crate::integrations::mcp_project::checked(root, Path::new(&path)).map_err(files::io)?;
    match std::fs::remove_file(path) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.into()),
        _ => Ok(()),
    }
}
