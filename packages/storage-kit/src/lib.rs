//! Standard per-user folders and safe private files.
//!
//! [`Storage`] gives an application one [`Folder`] for each kind of file:
//! settings, data, state, cache and runtime. A `Folder` reads and writes
//! whole files that are never half written. [`Storage::lock`] excludes other
//! processes while a file is changed.
#![doc = include_str!("../docs/getting-started.md")]

mod folder;
mod lock;
mod name;
mod page;
mod storage;

pub use folder::{Folder, MAX_FILE_BYTES};
pub use lock::Lock;
pub use page::{Page, PageLimit};
pub use storage::Storage;

use std::path::{Path, PathBuf};

/// Why a storage operation was refused or failed. Messages name files, never
/// their contents.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// The system reports no folder for this user.
    #[error("no per-user folder is available: the home folder is not set")]
    NoHome,
    /// The user's folders for other kinds of file lie inside the settings
    /// folder, so settings could not be moved or synced on their own.
    #[error(
        "settings would share {} with other files: give XDG_CONFIG_HOME a folder of its own",
        .0.display()
    )]
    SharedSettings(PathBuf),
    /// The application, file or lock name could not be used on every platform.
    #[error(
        "invalid storage name {0:?}: use at most 128 lowercase letters a-z, digits, `.`, `-` \
         and `_`, starting with a letter or digit"
    )]
    InvalidName(String),
    /// A [`PageLimit`] is 0 or more than 100.
    #[error("invalid page limit {0}: use 1 through 100")]
    InvalidLimit(usize),
    /// The folder is a link whose destination is missing, such as a drive that
    /// is not connected.
    #[error("{} links to a folder that is not available", .0.display())]
    Unavailable(PathBuf),
    /// A file or folder inside the storage folder is a link.
    #[error("{} is a link; link the whole storage folder instead", .0.display())]
    Linked(PathBuf),
    /// Something other than a regular file has the file's name.
    #[error("{} is not a regular file", .0.display())]
    NotFile(PathBuf),
    /// Something other than a folder is in the way.
    #[error("{} is not a folder", .0.display())]
    NotFolder(PathBuf),
    /// The contents exceed [`MAX_FILE_BYTES`].
    #[error("{} is larger than {} MiB", .0.display(), MAX_FILE_BYTES / 1024 / 1024)]
    TooLarge(PathBuf),
    /// The file no longer holds what the caller read. Nothing was written.
    #[error("{} changed since it was read", .0.display())]
    Changed(PathBuf),
    /// Another process still held the lock when the wait ended.
    #[error("another process is using {0}")]
    Busy(String),
    /// A filesystem operation failed.
    #[error("{}: {source}", .path.display())]
    Io {
        /// The file or folder being used.
        path: PathBuf,
        /// The system's error.
        source: std::io::Error,
    },
}

/// Result of a storage operation.
pub type Result<T> = std::result::Result<T, Error>;

/// Attach the path to a filesystem error.
fn at(path: &Path) -> impl FnOnce(std::io::Error) -> Error {
    move |source| Error::Io {
        path: path.to_path_buf(),
        source,
    }
}
