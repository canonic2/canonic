//! Bounded, no-follow skill inventories captured alongside configuration sources.

use super::{Bundle, File, invalid, valid_id};
use crate::integrations::agent_config::Result;
use crate::integrations::agent_config::layout::{Layer, Root};
use crate::integrations::agent_setup::storage;
use crate::integrations::mcp_project;
use std::{collections::BTreeMap, path::Path};

pub(crate) const FILE_LIMIT: usize = 16 * 1024 * 1024;
pub(crate) const TOTAL_LIMIT: usize = 128 * 1024 * 1024;

fn os_metadata(name: &str) -> bool {
    [".DS_Store", "Thumbs.db", "desktop.ini"]
        .iter()
        .any(|ignored| name.eq_ignore_ascii_case(ignored))
}

pub(crate) fn capture(root: &Root, local: bool) -> Result<BTreeMap<String, Bundle>> {
    let folder = root
        .skills(if local { Layer::Local } else { Layer::Shared })
        .to_string_lossy()
        .into_owned();
    let path = mcp_project::checked(&root.path, Path::new(&folder))?;
    let entries = match std::fs::read_dir(path) {
        Ok(v) => v,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(BTreeMap::new()),
        Err(e) => return Err(e.into()),
    };
    let mut bundles = BTreeMap::new();
    let mut total = 0;
    for entry in entries {
        let entry = entry?;
        let id = entry.file_name().to_str().unwrap_or_default().to_owned();
        if id == ".gitkeep" || (os_metadata(&id) && entry.file_type()?.is_file()) {
            continue;
        }
        if !valid_id(&id) || !entry.file_type()?.is_dir() {
            return Err(invalid(
                &id,
                "source",
                "expected a regular skill directory with a canonical ID",
            ));
        }
        if bundles.len() >= 2048 {
            return Err(invalid(&id, "source", "too many skills"));
        }
        let mut files = BTreeMap::new();
        walk(
            &root.path,
            &format!("{folder}/{id}"),
            "",
            &mut files,
            &mut total,
        )?;
        let bytes: usize = files.values().map(|f| f.bytes.len()).sum();
        if bytes > 64 * 1024 * 1024 {
            return Err(invalid(&id, "source", "bundle exceeds 64 MiB"));
        }
        bundles.insert(id.clone(), Bundle { id, files, local });
    }
    Ok(bundles)
}

fn walk(
    root: &Path,
    base: &str,
    relative: &str,
    files: &mut BTreeMap<String, File>,
    total: &mut usize,
) -> Result<()> {
    let directory = Path::new(base).join(relative);
    let path = mcp_project::checked(root, &directory)?;
    storage::safe(&path).map_err(|_| invalid(base, "source", "linked or invalid source path"))?;
    for entry in std::fs::read_dir(path)? {
        let entry = entry?;
        let name = entry
            .file_name()
            .to_str()
            .ok_or_else(|| invalid(base, "source", "non-UTF-8 file name"))?
            .to_owned();
        let kind = entry.file_type()?;
        if os_metadata(&name) && kind.is_file() {
            continue;
        }
        let child = if relative.is_empty() {
            name
        } else {
            format!("{relative}/{name}")
        };
        super::safe_path(&child).map_err(|_| invalid(base, "source", "unsafe file path"))?;
        if kind.is_dir() {
            if child.split('/').count() >= 32 {
                return Err(invalid(base, "source", "directory depth exceeds 32"));
            }
            walk(root, base, &child, files, total)?;
        } else if kind.is_file() {
            if files.len() >= 1024 {
                return Err(invalid(base, "source", "bundle exceeds 1024 files"));
            }
            let path = directory.join(entry.file_name());
            let (bytes, execute_bits) = storage::read_file(&root.join(&path))
                .map_err(|_| invalid(base, "source", "unsafe or unreadable regular file"))?
                .ok_or_else(|| invalid(base, "source", "file disappeared during capture"))?;
            #[cfg(unix)]
            if base.starts_with(".hub/local/") {
                use std::os::unix::fs::PermissionsExt;
                if entry.metadata()?.permissions().mode() & 0o077 != 0 {
                    return Err(invalid(
                        base,
                        "source",
                        "local skill files must have owner-only permissions",
                    ));
                }
            }
            *total += bytes.len();
            if *total > TOTAL_LIMIT {
                return Err(invalid(base, "source", "skill source set exceeds 128 MiB"));
            }
            files.insert(
                child,
                File {
                    bytes,
                    execute_bits,
                },
            );
        } else {
            return Err(invalid(
                base,
                "source",
                "skills accept only regular files and directories",
            ));
        }
    }
    Ok(())
}
