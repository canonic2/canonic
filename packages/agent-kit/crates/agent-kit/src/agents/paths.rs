//! Resolve declared files, overrides and alternate names before publication.
use super::{SURFACES, catalog, launch_command};
use crate::{Context, Error, Format, Result, Scope, hosts};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

#[derive(Clone, Copy)]
pub(crate) enum Home {
    Standard,
    Relative,
    Xdg,
    Custom(fn(&UserPath<'_>) -> Result<PathBuf>),
}

#[derive(Clone, Copy)]
pub(crate) enum Alternate {
    None,
    Jsonc,
    Custom(fn(&Path, Scope, PathBuf) -> Result<(PathBuf, Format)>),
}

pub(crate) struct Destination {
    pub path: PathBuf,
    pub format: Format,
    pub key: &'static str,
    pub entry: Value,
    pub surfaces: Vec<String>,
}

/// Resolve an agent's configuration file, MCP server key and format for `scope`,
/// honoring explicit home/XDG overrides and existing JSONC alternatives.
///
/// # Errors
/// Returns an error if the agent ID is unknown, unsupported in `scope`, or
/// multiple ambiguous configuration files exist.
pub fn destination_file(
    root: &Path,
    home: &Path,
    agent_homes: &BTreeMap<String, PathBuf>,
    id: &str,
    scope: Scope,
) -> Result<(PathBuf, &'static str, Format)> {
    selected(id)?.destination_file(root, home, agent_homes, scope)
}

fn selected(id: &str) -> Result<&'static hosts::Surface> {
    hosts::get(id).ok_or_else(|| {
        Error::selection(format!(
            "Unknown agent {id}; choose one of {}",
            catalog()
                .map(|(candidate, _)| candidate)
                .collect::<Vec<_>>()
                .join(", ")
        ))
    })
}

impl hosts::Surface {
    /// Resolve the selected MCP file, including home overrides and existing alternatives.
    ///
    /// # Errors
    /// Returns an error for an unsupported scope, invalid override or ambiguous destination.
    pub fn destination_file(
        &self,
        root: &Path,
        home: &Path,
        agent_homes: &BTreeMap<String, PathBuf>,
        scope: Scope,
    ) -> Result<(PathBuf, &'static str, Format)> {
        let file = self.file(scope).map_err(Error::selection)?;
        let path = match scope {
            Scope::Project => root.join(file.path),
            Scope::User => UserPath {
                home,
                overrides: agent_homes,
                id: self.id,
                relative: file.path,
            }
            .resolve(self.home)?,
        };
        let (path, format) = match self.alternate {
            Alternate::None => (path, file.format),
            Alternate::Jsonc => prefer_jsonc(path, file.format)?,
            Alternate::Custom(resolve) => resolve(root, scope, path)?,
        };
        if path.to_str().is_none() {
            return Err(Error::invalid("Agent configuration path is not Unicode"));
        }
        Ok((path, file.key, format))
    }
}

pub(crate) fn destination(context: &Context, id: &str, scope: Scope) -> Result<Destination> {
    if context.root.to_str().is_none() {
        return Err(Error::invalid(
            "Project path is not Unicode; agent configuration cannot represent it",
        ));
    }
    let project = scope == Scope::Project;
    // From home (or above it), several agents' project files are their user
    // files; project scope must never write user configuration.
    if project && context.home.starts_with(&context.root) {
        return Err(Error::selection(format!(
            "{} is your home folder or contains it, not a project; run setup from inside a project, or pass --scope user to configure this OS user's agents",
            context.root.display()
        )));
    }
    let surface = selected(id)?;
    let (path, key, format) =
        surface.destination_file(&context.root, &context.home, &context.agent_homes, scope)?;
    // Project files are often committed, so they name the command for PATH
    // lookup instead of this user's install path; user files keep the path.
    let program = launch_command(context, scope)?;
    let shared_surfaces = if project && !surface.shares_project_file_with.is_empty() {
        SURFACES
            .iter()
            .filter(|candidate| {
                candidate.id == surface.id
                    || surface.shares_project_file_with.contains(&candidate.id)
            })
            .map(|candidate| candidate.id.to_owned())
            .collect()
    } else {
        vec![id.into()]
    };
    Ok(Destination {
        path,
        key,
        format,
        entry: surface
            .schema
            .encode_stdio(
                &context.product,
                program,
                &context.arguments,
                None,
                &BTreeMap::new(),
            )
            .map_err(Error::invalid)?,
        surfaces: shared_surfaces,
    })
}

/// All inputs for a host's user-scope path. Never read the ambient environment.
pub(crate) struct UserPath<'a> {
    pub(super) home: &'a Path,
    pub(super) overrides: &'a BTreeMap<String, PathBuf>,
    pub(super) id: &'a str,
    pub(super) relative: &'a str,
}

impl UserPath<'_> {
    pub(super) fn absolute(&self, key: &str) -> Result<Option<&Path>> {
        let path = self.overrides.get(key).map(PathBuf::as_path);
        if path.is_some_and(Path::is_relative) {
            return Err(Error::invalid("Agent home override must be absolute"));
        }
        Ok(path)
    }

    fn resolve(&self, rule: Home) -> Result<PathBuf> {
        match rule {
            Home::Custom(resolve) => resolve(self),
            Home::Relative => Ok(self
                .absolute(self.id)?
                .unwrap_or(self.home)
                .join(self.relative)),
            Home::Xdg => self.xdg(),
            Home::Standard => self.standard(),
        }
    }

    fn standard(&self) -> Result<PathBuf> {
        let Some(directory) = self.absolute(self.id)? else {
            return Ok(self.home.join(self.relative));
        };
        let name = Path::new(self.relative)
            .file_name()
            .ok_or_else(|| Error::invalid("Agent configuration path has no file name"))?;
        Ok(directory.join(name))
    }

    pub(super) fn xdg(&self) -> Result<PathBuf> {
        let path = self.standard()?;
        let relative = Path::new(self.relative)
            .strip_prefix(".config")
            .map_err(|_| Error::invalid("XDG configuration must be relative to .config"))?;
        Ok(self
            .overrides
            .get("xdg")
            .filter(|p| p.is_absolute())
            .map_or(path, |config| config.join(relative)))
    }
}

fn prefer_jsonc(path: PathBuf, format: Format) -> Result<(PathBuf, Format)> {
    let alternate = path.with_extension("jsonc");
    if !alternate.exists() {
        return Ok((path, format));
    }
    if path.exists() {
        return Err(Error::invalid(format!(
            "Both {} and {} exist; choose one host configuration first",
            path.display(),
            alternate.display()
        )));
    }
    Ok((alternate, Format::Jsonc))
}

pub(crate) fn supports_project_directory(id: &str) -> bool {
    hosts::get(id).is_some_and(|host| {
        matches!(
            host.support(hosts::Feature::StdioCwd),
            hosts::Support::Supported { .. }
        )
    })
}

pub(crate) fn project_directory(entry: &mut Value, id: &str, context: &Context) {
    if supports_project_directory(id) {
        entry["cwd"] = json!(context.root);
    }
}
