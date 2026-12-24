//! Private, application-rendered context for a local agent or a manual handoff.
//!
//! Use a trusted, application-owned parent. Exclude competing writers while
//! preparing, checking and handing off the files. A check is a snapshot and
//! does not grant the reader any authority to act on the contents.

use crate::{
    relay::{Error, Result, error},
    storage,
};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, Metadata},
    path::{Component, Path, PathBuf},
};

fn unavailable() -> Error {
    error(
        "context_files",
        "Private context files unavailable or changed",
    )
}

fn budget() -> Error {
    error("context_budget", "Private context exceeds the byte limit")
}

/// A host may keep the paths after explicitly taking over cleanup.
#[derive(Clone)]
pub struct Paths {
    pub context: PathBuf,
    pub prompt: Option<PathBuf>,
}

/// A short-lived directory with a required context and optional prompt.
/// Default cleanup removes only the original, unchanged documents and
/// their empty directory. Keep the handle alive until the reader finishes.
pub struct Bundle {
    paths: Paths,
    directory: Identity,
    context: Document,
    prompt: Option<Document>,
    retained: bool,
}

impl Bundle {
    /// Write the caller's exact UTF-8 bytes. The renderer receives the final
    /// context path so it can refer to that file. Return `Ok(None)` for a
    /// context-only handoff. Neither file is ever sent automatically.
    ///
    /// The parent must be an existing absolute directory without links or
    /// parent traversal. The host supplies a private ACL on non-Unix systems.
    ///
    /// # Errors
    /// Rejects unsafe storage, a failed renderer or a combined size above
    /// `limit` or [`storage::LIMIT`]. Renderer errors are returned as supplied.
    pub fn prepare(
        parent: &Path,
        limit: u64,
        context: &str,
        render: impl FnOnce(&Path) -> Result<Option<String>>,
    ) -> Result<Self> {
        Self::prepare_named(parent, limit, context, "prompt", render)
    }

    /// As in [`Self::prepare`], using a caller-selected stem for the
    /// optional Markdown file. Supply just the stem without the extension.
    ///
    /// # Errors
    /// Also rejects reserved names and stems outside 1 to 128 ASCII
    /// letters, digits, underscores or hyphens.
    pub fn prepare_named(
        parent: &Path,
        limit: u64,
        context: &str,
        stem: &str,
        render: impl FnOnce(&Path) -> Result<Option<String>>,
    ) -> Result<Self> {
        if !(1..=128).contains(&stem.len())
            || !stem
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
        {
            return Err(unavailable());
        }
        let name = stem.to_ascii_lowercase();
        if matches!(name.as_str(), "context" | "con" | "prn" | "aux" | "nul")
            || (name.len() == 4
                && (name.starts_with("com") || name.starts_with("lpt"))
                && name.as_bytes()[3].is_ascii_digit())
        {
            return Err(unavailable());
        }
        let remaining = limit
            .min(storage::LIMIT)
            .checked_sub(context.len() as u64)
            .ok_or_else(budget)?;
        if !parent.is_absolute()
            || parent.components().any(|c| c == Component::ParentDir)
            || !parent.is_dir()
        {
            return Err(unavailable());
        }
        storage::safe(parent).map_err(|_| unavailable())?;
        let mut builder = tempfile::Builder::new();
        builder.prefix("context-");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            builder.permissions(fs::Permissions::from_mode(0o700));
        }
        let temp = builder.tempdir_in(parent).map_err(|_| unavailable())?;
        let directory = identity(temp.path(), true)?;
        let path = temp.path().join("context.md");
        let document = Document::write(&path, context)?;
        let mut bundle = Self {
            paths: Paths {
                context: path,
                prompt: None,
            },
            directory,
            context: document,
            prompt: None,
            retained: false,
        };
        // Do not recursively delete anything a reader might create later.
        let root = temp.keep();
        if let Some(prompt) = render(&bundle.paths.context)? {
            if prompt.len() as u64 > remaining {
                return Err(budget());
            }
            bundle.check_directory()?;
            let path = root.join(format!("{stem}.md"));
            bundle.prompt = Some(Document::write(&path, &prompt)?);
            bundle.paths.prompt = Some(path);
        }
        bundle.verify()?;
        Ok(bundle)
    }

    fn check_directory(&self) -> Result<&Path> {
        let root = self.paths.context.parent().ok_or_else(unavailable)?;
        if identity(root, true)? != self.directory {
            return Err(unavailable());
        }
        Ok(root)
    }

    /// Verify both files immediately before showing or dispatching a link.
    ///
    /// # Errors
    /// Rejects missing, linked, changed or unreadable documents and a
    /// replaced directory. Unix checks also require private modes, one
    /// hard link per document and the original device and inode.
    pub fn verify(&self) -> Result<&Paths> {
        self.check_directory()?;
        self.context.verify(&self.paths.context)?;
        if let Some(prompt) = &self.prompt {
            prompt.verify(self.paths.prompt.as_deref().ok_or_else(unavailable)?)?;
        }
        Ok(&self.paths)
    }

    /// Transfer cleanup to the host for an asynchronous or manual reader.
    ///
    /// # Errors
    /// Requires a successful [`Self::verify`] at the transfer boundary.
    pub fn keep(mut self) -> Result<Paths> {
        self.verify()?;
        self.retained = true;
        Ok(self.paths.clone())
    }
}

impl Drop for Bundle {
    fn drop(&mut self) {
        if self.retained {
            return;
        }
        let Ok(root) = self.check_directory() else {
            return;
        };
        if let (Some(doc), Some(path)) = (&self.prompt, &self.paths.prompt) {
            doc.remove(path);
        }
        self.context.remove(&self.paths.context);
        let _ = fs::remove_dir(root);
    }
}

struct Document {
    identity: Identity,
    length: u64,
    digest: [u8; 32],
}

impl Document {
    fn write(path: &Path, text: &str) -> Result<Self> {
        storage::write(path, text, true, None).map_err(|_| unavailable())?;
        Ok(Self {
            identity: identity(path, false)?,
            length: text.len() as u64,
            digest: Sha256::digest(text.as_bytes()).into(),
        })
    }

    fn verify(&self, path: &Path) -> Result<()> {
        if identity(path, false)? != self.identity {
            return Err(unavailable());
        }
        let (content, _) = storage::read_bounded(path, self.length)
            .map_err(|_| unavailable())?
            .ok_or_else(unavailable)?;
        if content.len() as u64 != self.length || Sha256::digest(content)[..] != self.digest {
            return Err(unavailable());
        }
        Ok(())
    }

    fn remove(&self, path: &Path) {
        if self.verify(path).is_ok() {
            let _ = storage::remove(path);
        }
    }
}

fn identity(path: &Path, directory: bool) -> Result<Identity> {
    storage::safe(path).map_err(|_| unavailable())?;
    let metadata = fs::symlink_metadata(path).map_err(|_| unavailable())?;
    if (directory && !metadata.is_dir()) || (!directory && !metadata.is_file()) {
        return Err(unavailable());
    }
    identify(&metadata)
}

#[cfg(unix)]
type Identity = (u64, u64);

#[cfg(unix)]
fn identify(metadata: &Metadata) -> Result<Identity> {
    use std::os::unix::fs::MetadataExt;
    if metadata.mode() & 0o077 != 0
        || (metadata.is_file() && (metadata.nlink() != 1 || metadata.mode() & 0o100 != 0))
    {
        return Err(unavailable());
    }
    Ok((metadata.dev(), metadata.ino()))
}

#[cfg(not(unix))]
type Identity = std::time::SystemTime;

#[cfg(not(unix))]
fn identify(metadata: &Metadata) -> Result<Identity> {
    metadata.created().map_err(|_| unavailable())
}
