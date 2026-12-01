//! Compose resolves auxiliary YAML/environment inputs; file resources get private snapshots.

use super::{Error, Plan, Result, Value, resolve, storage};
use std::{io::Read, path::Path};

pub(super) fn references(service: &Value, model: &Value, field: &str) -> Result<()> {
    for kind in ["secrets", "configs"] {
        for reference in service[kind].as_array().into_iter().flatten() {
            let source = if let Some(source) = reference.as_str() {
                source
            } else {
                resolve::fields(
                    reference,
                    &["source", "target", "uid", "gid", "mode"],
                    &format!("{field}/{kind}"),
                )?;
                reference["source"].as_str().ok_or_else(|| {
                    Error::new("compose_input", format!("{field}/{kind}: source missing"))
                })?
            };
            if model[kind].get(source).is_none() {
                return Err(Error::new(
                    "compose_input",
                    format!("{field}/{kind}/{source}: resource definition missing"),
                ));
            }
        }
    }
    Ok(())
}

pub(super) fn snapshot(
    plan: &mut Plan,
    owner: &crate::workspaces::model::Binding,
    directory: &Path,
) -> Result<()> {
    storage::verify(owner)?;
    let snapshot_directory = storage::binding(directory)?;
    if snapshot_directory.path != directory || !directory.starts_with(&owner.path) {
        return Err(Error::new(
            "compose_storage",
            "resource snapshots require private owned storage",
        ));
    }
    let mut model = plan.model.clone();
    let mut total = 0;
    let mut count = 0;
    for kind in ["secrets", "configs"] {
        for (name, resource) in model
            .get_mut(kind)
            .and_then(Value::as_object_mut)
            .into_iter()
            .flatten()
        {
            resolve::fields(
                resource,
                &["name", "file", "environment", "content", "external"],
                &format!("{kind}/{name}"),
            )?;
            if resource["external"] == true {
                return Err(resolve::unsupported(
                    &format!("{kind}/{name}"),
                    "external resources have no owned local input",
                    None,
                ));
            }
            let sources = ["file", "environment", "content"];
            if sources
                .iter()
                .filter(|key| resource.get(**key).is_some())
                .count()
                != 1
            {
                return Err(Error::new(
                    "compose_input",
                    format!("{kind}/{name}: select one file, environment or content source"),
                ));
            }
            if let Some(file) = resource["file"].as_str() {
                let file = plan.directory.join(file.replace("$$", "$"));
                let mut options = std::fs::OpenOptions::new();
                options.read(true);
                #[cfg(unix)]
                {
                    use std::os::unix::fs::OpenOptionsExt;
                    options.custom_flags(nix::libc::O_NONBLOCK);
                }
                let mut input = options.open(file)?;
                if !input.metadata()?.is_file() {
                    return Err(Error::new(
                        "compose_input",
                        "Compose resource must be a regular file",
                    ));
                }
                let mut bytes = Vec::new();
                input
                    .by_ref()
                    .take(1024 * 1024 + 1)
                    .read_to_end(&mut bytes)?;
                total += bytes.len();
                count += 1;
                if bytes.len() > 1024 * 1024 || total > 4 * 1024 * 1024 || count > 256 {
                    return Err(Error::new(
                        "compose_input_limit",
                        "Compose resource snapshots exceed their input budget",
                    ));
                }
                storage::verify(owner)?;
                storage::verify(&snapshot_directory)?;
                let path = directory.join(format!("resource-{count}"));
                storage::atomic(&path, &bytes)?;
                plan.snapshot_digests.insert(
                    format!("resource-{count}"),
                    super::super::process::digest(&bytes)?,
                );
                resolve::pin(plan, &path, &owner.path)?;
                resource["file"] = serde_json::json!(path.to_string_lossy().replace('$', "$$"));
            }
        }
    }
    plan.model = model;
    Ok(())
}

pub(super) fn cleanup(plan: &Plan) -> Result<()> {
    if let Some(binding) = &plan.snapshots {
        remove(binding)?;
    }
    Ok(())
}

fn remove(binding: &crate::workspaces::model::Binding) -> Result<()> {
    match std::fs::symlink_metadata(&binding.path) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        result => {
            result?;
        }
    }
    storage::verify(binding)?;
    std::fs::remove_dir_all(&binding.path)?;
    Ok(())
}

/// Keep prepared files only after their exact plan enters the durable registry.
/// Only Unix runtime admission prepares them.
#[cfg(unix)]
#[derive(Default)]
pub(crate) struct Pending {
    directories: Vec<crate::workspaces::model::Binding>,
}

#[cfg(unix)]
impl Pending {
    pub(crate) fn track(&mut self, plan: &super::super::process::model::Plan) {
        self.directories
            .extend(plan.services.values().filter_map(|service| {
                service
                    .compose
                    .as_ref()
                    .and_then(|plan| plan.snapshots.clone())
            }));
    }

    pub(crate) fn admit<'a>(
        &mut self,
        plans: impl Iterator<Item = &'a super::super::process::model::Plan>,
    ) {
        let admitted: std::collections::BTreeSet<_> = plans
            .flat_map(|plan| plan.services.values())
            .filter_map(|service| {
                service
                    .compose
                    .as_ref()?
                    .snapshots
                    .as_ref()
                    .map(|binding| binding.path.clone())
            })
            .collect();
        self.directories
            .retain(|binding| !admitted.contains(&binding.path));
    }
}

#[cfg(unix)]
impl Drop for Pending {
    fn drop(&mut self) {
        for binding in &self.directories {
            let _ = remove(binding);
        }
    }
}
