//! Optional local adapter. Use in a trusted workspace, under the application's
//! own path authorization and writer lock. No link in the selected path may
//! be traversed. Use OS confinement for concurrent untrusted filesystem writers.
use super::{
    Error,
    edit::{Batch, Change},
    read::{Content, Limits},
};
use crate::storage;
use std::{fs, path::Path};

pub enum Snapshot {
    File(Vec<u8>),
    Directory(Vec<String>),
}

impl Snapshot {
    /// Read an already authorized absolute file or a single directory level.
    /// Directory entries are UTF-8 basenames, with a slash on child directories.
    /// Bound both the retained names and the number of entries.
    ///
    /// # Errors
    /// Refuses links, special files, oversized input and invalid directory names.
    pub fn open(path: &Path, bytes: usize, entries: usize) -> Result<Self, Error> {
        if !path.is_absolute()
            || path
                .components()
                .any(|c| c == std::path::Component::ParentDir)
        {
            return Err(Error::Target);
        }
        storage::safe(path).map_err(|_| Error::Target)?;
        let kind = fs::symlink_metadata(path)
            .map_err(|_| Error::Target)?
            .file_type();
        if kind.is_file() {
            let limit = u64::try_from(bytes)
                .ok()
                .filter(|&n| n < u64::MAX)
                .ok_or(Error::Limit)?;
            let (content, _) = storage::read_bounded(path, limit)
                .map_err(|_| Error::Target)?
                .ok_or(Error::Target)?;
            return Ok(Self::File(content));
        }
        if !kind.is_dir() {
            return Err(Error::Target);
        }
        let mut names = Vec::new();
        let mut remaining = bytes;
        for entry in fs::read_dir(path).map_err(|_| Error::Target)? {
            if names.len() >= entries {
                return Err(Error::Limit);
            }
            let entry = entry.map_err(|_| Error::Target)?;
            let mut name = entry.file_name().into_string().map_err(|_| Error::Binary)?;
            if name.contains(['\n', '\r']) {
                return Err(Error::Input);
            }
            if entry.file_type().map_err(|_| Error::Target)?.is_dir() {
                name.push('/');
            }
            remaining = remaining.checked_sub(name.len()).ok_or(Error::Limit)?;
            names.push(name);
        }
        names.sort_unstable();
        Ok(Self::Directory(names))
    }

    /// # Errors
    /// Rejects invalid paging parameters and unsupported content.
    pub fn page(&self, limits: &Limits, offset: usize, count: usize) -> Result<Content<'_>, Error> {
        match self {
            Self::File(bytes) => limits.read(bytes, offset, count),
            Self::Directory(names) => limits
                .page(names.iter().map(String::as_str), offset, count)
                .map(Content::Text),
        }
    }
}

/// Read an authorized edit target using the kit's regular-file and size checks.
/// A missing target is represented by None.
///
/// # Errors
/// Refuses unsafe paths, oversized files and binary content.
pub fn text(path: &Path) -> Result<Option<String>, Error> {
    if !path.is_absolute()
        || path
            .components()
            .any(|c| c == std::path::Component::ParentDir)
    {
        return Err(Error::Target);
    }
    let text = storage::read(path).map_err(|_| Error::Target)?;
    if text.as_ref().is_some_and(|value| value.contains('\0')) {
        return Err(Error::Binary);
    }
    Ok(text)
}

#[cfg(feature = "sessions")]
pub(super) fn sync_mark(path: &Path, current: &str, marked: bool) -> Result<String, Error> {
    let next = super::edit::with_mark(current.to_owned(), marked);
    if current != next {
        let staged = storage::stage(path, &next, false).map_err(|_| Error::Target)?;
        install(path, Some(staged), Some(current))?;
    }
    Ok(next)
}

impl Batch {
    /// Publish one replacement or creation.
    ///
    /// # Errors
    /// Refuses multi-file changes, deletions and failures from [`Self::publish`].
    pub fn publish_file(
        &self,
        private: bool,
        approve: impl FnOnce(&Change) -> bool,
    ) -> Result<(), Error> {
        let [change] = self.changes() else {
            return Err(Error::Input);
        };
        if change.after.is_none() {
            return Err(Error::Input);
        }
        self.publish(private, |_| approve(change))
    }

    /// Publish in a trusted workspace under an exclusive application writer
    /// lock. Approve every path, including missing parents, together. Private
    /// mode sets owner-only permissions on new Unix entries. Preserve ordinary
    /// file modes on moves unless private mode was requested.
    ///
    /// This is a sequence of durable file operations. Readers may observe
    /// intermediate states. For atomic multi-file visibility or crash recovery,
    /// use a transactional host store with the same [`Self::changes`].
    ///
    /// # Errors
    /// Denial or initial drift writes nothing. Later errors may leave empty
    /// parent directories. Attempt to restore files in reverse order on failure.
    /// Reconcile all paths on [`Error::Partial`].
    pub fn publish(
        &self,
        private: bool,
        approve: impl FnOnce(&[Change]) -> bool,
    ) -> Result<(), Error> {
        let changes = self.changes();
        if !approve(changes) {
            return Err(Error::Target);
        }
        verify(changes)?;
        let mut prepared = Vec::with_capacity(changes.len());
        for change in changes {
            let after = change
                .after
                .as_ref()
                .map(|body| {
                    storage::stage_with_source(
                        &change.path,
                        body.as_bytes(),
                        private,
                        storage::LIMIT,
                        change.moved_from.as_deref(),
                    )
                })
                .transpose()
                .map_err(|_| Error::Target)?;
            let before = change
                .before
                .as_ref()
                .map(|body| storage::stage(&change.path, body, false))
                .transpose()
                .map_err(|_| Error::Target)?;
            prepared.push((change, after, before));
        }
        verify(changes)?;
        let mut applied = Vec::with_capacity(changes.len());
        for (change, after, before) in prepared {
            applied.push((change, before));
            if let Err(error) = install(&change.path, after, change.before.as_deref()) {
                let mut failure = error;
                for (item, backup) in applied.into_iter().rev() {
                    if !unchanged(item)
                        && install(&item.path, backup, item.after.as_deref()).is_err()
                    {
                        failure = Error::Partial;
                    }
                }
                return Err(failure);
            }
        }
        Ok(())
    }
}

fn unchanged(change: &Change) -> bool {
    text(&change.path).is_ok_and(|current| current == change.before)
}

fn verify(changes: &[Change]) -> Result<(), Error> {
    if changes.iter().all(unchanged) {
        Ok(())
    } else {
        Err(Error::Conflict)
    }
}

fn install(
    path: &Path,
    file: Option<storage::Staged>,
    expected: Option<&str>,
) -> Result<(), Error> {
    let result = if let Some(staged) = file {
        staged.replace(expected)
    } else {
        if text(path)?.as_deref() != expected {
            return Err(Error::Conflict);
        }
        storage::remove(path)
    };
    result.map_err(|err| match err {
        crate::Error::Conflict(_) => Error::Conflict,
        _ => Error::Target,
    })
}
