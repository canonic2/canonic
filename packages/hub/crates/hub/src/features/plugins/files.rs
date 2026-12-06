//! Bounded, non-executing reads confined to a selected checkout/tool root.

use crate::workspaces::{Error, Result};
use std::path::{Component, Path, PathBuf};

pub(super) const MAX_ARTIFACT: u64 = 32 * 1024;
pub(super) const MAX_ENTRIES: usize = 128;

pub(super) fn relative(value: &str, dot: bool) -> Result<PathBuf> {
    if dot && value == "." {
        return Ok(PathBuf::new());
    }
    let path = Path::new(value);
    let normalized: PathBuf = path.components().collect();
    if value.is_empty()
        || value.len() > 1024
        || value.contains('\\')
        || value.chars().any(char::is_control)
        || normalized.as_os_str() != path.as_os_str()
        || path
            .components()
            .any(|c| !matches!(c, Component::Normal(_)))
    {
        return Err(Error::new(
            "plugin_path",
            "plugin paths must be bounded checkout-relative paths without traversal",
        ));
    }
    Ok(path.to_owned())
}

pub(super) struct Files<'a> {
    pub(super) checkout: &'a Path,
    pub(super) root: PathBuf,
}

impl<'a> Files<'a> {
    pub(super) fn new(checkout: &'a Path, root: &str) -> Result<Self> {
        let root = relative(root, true)?;
        if !root.as_os_str().is_empty() {
            crate::integrations::mcp_project::checked(checkout, &root).map_err(io)?;
        }
        Ok(Self { checkout, root })
    }

    pub(super) fn path(&self, relative_path: &str) -> Result<PathBuf> {
        let path = self.root.join(relative(relative_path, false)?);
        crate::integrations::mcp_project::checked(self.checkout, &path).map_err(io)
    }

    pub(super) fn read(&self, path: &str) -> Result<Option<Vec<u8>>> {
        self.read_limit(path, MAX_ARTIFACT)
    }

    pub(super) fn read_limit(&self, path: &str, limit: u64) -> Result<Option<Vec<u8>>> {
        let relative = self.root.join(relative(path, false)?);
        let checked =
            crate::integrations::mcp_project::checked(self.checkout, &relative).map_err(io)?;
        match checked.symlink_metadata() {
            Ok(meta) if !meta.is_file() => {
                return Err(Error::new(
                    "plugin_file",
                    "plugin input must be a regular file",
                ));
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e.into()),
            _ => {}
        }
        crate::integrations::mcp_project::read_bounded(self.checkout, &relative, limit).map_err(io)
    }

    pub(super) fn directory(&self, path: &str) -> Result<bool> {
        match self.path(path)?.symlink_metadata() {
            Ok(meta) if meta.is_dir() => Ok(true),
            Ok(_) => Err(Error::new("plugin_layout", "expected a tool directory")),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(e) => Err(e.into()),
        }
    }

    pub(super) fn directories(&self, path: &str) -> Result<Vec<String>> {
        if !self.directory(path)? {
            return Ok(Vec::new());
        }
        let mut names = Vec::new();
        for (index, entry) in std::fs::read_dir(self.path(path)?)?.enumerate() {
            if index >= MAX_ENTRIES {
                return Err(Error::new(
                    "plugin_capacity",
                    "tool directory exceeds 128 entries",
                ));
            }
            let entry = entry?;
            let name = entry
                .file_name()
                .into_string()
                .map_err(|_| Error::new("plugin_path", "tool paths must be UTF-8"))?;
            let relative = format!("{path}/{name}");
            self.path(&relative)?;
            if entry.file_type()?.is_dir() {
                names.push(relative);
            }
        }
        names.sort();
        Ok(names)
    }
}

pub(super) fn io(_: anyhow::Error) -> Error {
    Error::new(
        "plugin_file",
        "plugin file is unreadable, linked, private with unsafe permissions, or exceeds its size bound",
    )
}
