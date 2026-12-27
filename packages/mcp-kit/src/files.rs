//! Opt-in, blocking filesystem adapters for resources and bundled skills.
//!
//! Open a trusted root once, then supply decoded relative names. Keep secrets
//! and unrelated files outside the served tree. The application still decides
//! who may read each resource. No request opens a path implicitly.

use crate::{
    ReadResourceResult, ResourceContents, ResourceError, SkillCatalog, SkillDefinition, SkillError,
    SkillFile, resource, skill,
};
use cap_fs_ext::{DirExt, FollowSymlinks, OpenOptionsFollowExt};
use cap_std::fs::{Dir, OpenOptions};
use std::{
    io::{self, Read},
    path::Path,
    sync::Arc,
};

/// Maximum nested directories below a selected root.
pub const MAX_DEPTH: usize = 32;

/// A refused filesystem operation. Keep source errors in server diagnostics.
#[derive(Debug, thiserror::Error)]
pub enum FileError {
    /// Absolute, hidden, nonportable or nonregular entry.
    #[error("expected a visible relative path to a regular file or directory")]
    Path,
    /// An entry could not be opened, enumerated or read.
    #[error("cannot read the selected directory or file")]
    Io(#[from] io::Error),
    /// A file, directory or complete snapshot exceeded a limit.
    #[error("file source exceeds its {0} limit")]
    Limit(&'static str),
    /// Invalid text in a text-only resource.
    #[error("expected a UTF-8 resource")]
    Encoding,
    /// Invalid resource metadata or contents.
    #[error(transparent)]
    Resource(#[from] ResourceError),
    /// The skill snapshot failed normal catalog validation.
    #[error(transparent)]
    Skill(#[from] SkillError),
}

/// A directory capability. Each child is opened relative to its parent
/// without following symbolic links.
pub struct FileRoot(Dir);

impl FileRoot {
    /// Opens a directory selected by the application, never by the caller.
    /// The path to this root and its ancestors must be trusted.
    ///
    /// # Errors
    /// Refuses a symbolic link, missing entry or non-directory.
    pub fn open(root: impl AsRef<Path>) -> Result<Self, FileError> {
        let root = root.as_ref();
        if !std::fs::symlink_metadata(root)?.is_dir() {
            return Err(FileError::Path);
        }
        Ok(Self(Dir::open_ambient_dir(
            root,
            cap_std::ambient_authority(),
        )?))
    }

    /// Reads a regular file as UTF-8 into one resource result.
    /// Supply a decoded relative name, using `/` between components.
    ///
    /// # Errors
    /// Refuses invalid paths, oversized reads, invalid UTF-8 and invalid metadata.
    pub fn text(
        &self,
        uri: &str,
        path: &str,
        mime: Option<String>,
    ) -> Result<ReadResourceResult, FileError> {
        let bytes = self.read(uri, path)?;
        let text = String::from_utf8(bytes).map_err(|_| FileError::Encoding)?;
        Ok(ReadResourceResult::new(vec![ResourceContents::text(
            uri, mime, text,
        )?])?)
    }

    /// Reads a regular file as a binary resource.
    ///
    /// # Errors
    /// Refuses invalid paths, oversized reads and invalid metadata.
    pub fn blob(
        &self,
        uri: &str,
        path: &str,
        mime: Option<String>,
    ) -> Result<ReadResourceResult, FileError> {
        let bytes = self.read(uri, path)?;
        Ok(ReadResourceResult::new(vec![ResourceContents::blob(
            uri, mime, &bytes,
        )?])?)
    }

    fn read(&self, uri: &str, path: &str) -> Result<Vec<u8>, FileError> {
        resource::validate_uri(uri)?;
        if path.len() > resource::MAX_URI_BYTES {
            return Err(FileError::Limit("path byte"));
        }
        let mut parts = path.split('/');
        let leaf = parts.next_back().ok_or(FileError::Path)?;
        check_name(leaf)?;
        let mut child = None;
        for (depth, part) in parts.enumerate() {
            if depth >= MAX_DEPTH {
                return Err(FileError::Limit("directory depth"));
            }
            check_name(part)?;
            child = Some(child.as_ref().unwrap_or(&self.0).open_dir_nofollow(part)?);
        }
        let dir = child.as_ref().unwrap_or(&self.0);
        read_file(
            dir,
            leaf,
            dir.symlink_metadata(leaf)?.is_file(),
            resource::MAX_BYTES,
        )
    }

    /// Loads every immediate child directory as one skill under `base_uri`.
    /// Reads all regular files in deterministic order. UTF-8 files without NUL
    /// bytes become text. The normal catalog requires a valid root `SKILL.md`.
    /// Changes on disk after loading do not affect the returned snapshot.
    ///
    /// # Errors
    /// Rejects invalid entries, symlinks, excessive snapshots and invalid
    /// manifests. A failure publishes no partial catalog.
    pub fn skills(&self, base_uri: &str) -> Result<SkillCatalog, FileError> {
        let root = skill::canonical_root(base_uri)?;
        let mut definitions = Vec::new();
        let mut remaining = Budget::default();
        for name in names(&self.0, skill::MAX_SKILLS)? {
            let child = self.0.open_dir_nofollow(&name)?;
            let mut files = Vec::new();
            remaining.skill_bytes = skill::MAX_SKILL_BYTES;
            remaining.collect(&child, "", 1, &mut files)?;
            definitions.push(SkillDefinition::new(format!("{root}/{name}"), files));
        }
        Ok(SkillCatalog::new(definitions)?)
    }
}

fn check_name(name: &str) -> Result<(), FileError> {
    if name.is_empty()
        || name.starts_with('.')
        || name.ends_with(['.', ' '])
        || name.contains(['/', '\\', ':'])
        || name.chars().any(char::is_control)
    {
        return Err(FileError::Path);
    }
    Ok(())
}

fn read_file(
    directory: &Dir,
    name: &str,
    regular: bool,
    limit: usize,
) -> Result<Vec<u8>, FileError> {
    if !regular {
        return Err(FileError::Path);
    }
    let mut options = OpenOptions::new();
    options.read(true).follow(FollowSymlinks::No);
    let file = directory.open_with(name, &options)?;
    let metadata = file.metadata()?;
    if !metadata.is_file() {
        return Err(FileError::Path);
    }
    if metadata.len() > limit as u64 {
        return Err(FileError::Limit("byte"));
    }
    let mut bytes = Vec::new();
    file.take(limit as u64 + 1).read_to_end(&mut bytes)?;
    if bytes.len() > limit {
        return Err(FileError::Limit("byte"));
    }
    Ok(bytes)
}

fn names(directory: &Dir, limit: usize) -> Result<Vec<String>, FileError> {
    let mut names = Vec::new();
    for entry in directory.entries()? {
        if names.len() == limit {
            return Err(FileError::Limit("entry count"));
        }
        let name = entry?
            .file_name()
            .into_string()
            .map_err(|_| FileError::Path)?;
        check_name(&name)?;
        names.push(name);
    }
    names.sort_unstable();
    Ok(names)
}

struct Budget {
    files: usize,
    directories: usize,
    total_bytes: usize,
    skill_bytes: usize,
}

impl Default for Budget {
    fn default() -> Self {
        Self {
            files: skill::MAX_STORED_FILES,
            directories: skill::MAX_DIRECTORIES,
            total_bytes: skill::MAX_STORED_BYTES,
            skill_bytes: skill::MAX_SKILL_BYTES,
        }
    }
}

impl Budget {
    fn collect(
        &mut self,
        dir: &Dir,
        prefix: &str,
        depth: usize,
        files: &mut Vec<SkillFile>,
    ) -> Result<(), FileError> {
        if depth > MAX_DEPTH || self.directories == 0 {
            return Err(FileError::Limit("directory"));
        }
        self.directories -= 1;
        for name in names(dir, self.files + self.directories)? {
            let path = format!("{prefix}{name}");
            if path.len() > resource::MAX_URI_BYTES {
                return Err(FileError::Limit("path byte"));
            }
            let metadata = dir.symlink_metadata(&name)?;
            if metadata.is_dir() {
                let child = dir.open_dir_nofollow(&name)?;
                self.collect(&child, &format!("{path}/"), depth + 1, files)?;
                continue;
            }
            if self.files == 0 || files.len() == skill::MAX_FILES {
                return Err(FileError::Limit("file count"));
            }
            let bytes = read_file(
                dir,
                &name,
                metadata.is_file(),
                self.skill_bytes
                    .min(self.total_bytes)
                    .min(resource::MAX_BYTES),
            )?;
            self.files -= 1;
            self.skill_bytes -= bytes.len();
            self.total_bytes -= bytes.len();
            let text = !bytes.contains(&0) && std::str::from_utf8(&bytes).is_ok();
            files.push(SkillFile {
                path,
                bytes: Arc::from(bytes),
                text,
                mime_type: None,
            });
        }
        Ok(())
    }
}
