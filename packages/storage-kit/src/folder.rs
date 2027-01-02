//! Whole private files inside one folder.
//!
//! The folder itself may be a link, so a user can keep it elsewhere. Nothing
//! below it may be a symbolic link: a write replaces the file, which would
//! silently detach the link from its destination.

use crate::{Error, Page, PageLimit, Result, at, name, page::Collector};
use std::{
    fs::{self, File, FileType, OpenOptions},
    io::{self, ErrorKind, Read, Write},
    path::{Path, PathBuf},
    thread,
    time::{Duration, Instant},
};
use tempfile::NamedTempFile;

/// How long a write waits for other programs to close the file on Windows.
const PATIENCE: Duration = Duration::from_millis(500);
const RETRY: Duration = Duration::from_millis(10);

/// The largest file [`Folder`] reads or writes. Open a larger one, such as a
/// database, yourself from [`Folder::prepare`].
pub const MAX_FILE_BYTES: u64 = 16 * 1024 * 1024;

/// A private folder of whole files.
///
/// File names are relative, `/`-separated and lowercase on every platform,
/// such as `credentials/bank.json`. An invalid name returns
/// [`Error::InvalidName`] from every method.
#[derive(Clone, Debug)]
pub struct Folder {
    path: PathBuf,
}

impl Folder {
    pub(crate) fn new(path: PathBuf) -> Self {
        Self { path }
    }

    /// Where the folder is, whether or not it exists yet.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Create the folder if it is missing and return its path, for files that
    /// another library opens, such as databases and sockets.
    ///
    /// New folders are private to the user on macOS and Linux, and inherit
    /// their permissions on Windows. An existing folder keeps its own.
    ///
    /// # Errors
    /// Returns [`Error::Unavailable`] when the folder is a link to somewhere
    /// missing, [`Error::NotFolder`] and filesystem errors.
    pub fn prepare(&self) -> Result<&Path> {
        if !self.exists()? {
            create_folders(&self.path).map_err(at(&self.path))?;
        }
        Ok(&self.path)
    }

    /// Read a file, or `None` when it does not exist.
    ///
    /// # Errors
    /// Returns [`Error::Unavailable`] rather than `None` when the folder is a
    /// link to somewhere missing, [`Error::Linked`], [`Error::NotFile`],
    /// [`Error::NotFolder`], [`Error::TooLarge`] and filesystem errors.
    pub fn read(&self, name: &str) -> Result<Option<Vec<u8>>> {
        let Some(path) = self.find_file(name)? else {
            return self.nothing(None);
        };
        match read_file(&path)? {
            Some(contents) => Ok(Some(contents)),
            None => self.nothing(None),
        }
    }

    /// Write a file, replacing any existing contents.
    ///
    /// Readers see the old contents or the new ones, never a mixture, and a
    /// failure leaves the old contents in place. Missing folders are created.
    /// The file is private to the user on macOS and Linux, and inherits its
    /// permissions on Windows.
    ///
    /// # Errors
    /// Returns [`Error::Unavailable`], [`Error::Linked`], [`Error::NotFile`],
    /// [`Error::NotFolder`], [`Error::TooLarge`] and filesystem errors.
    pub fn write(&self, name: &str, contents: &[u8]) -> Result<()> {
        let (folders, file) = split(name)?;
        let (path, staged) = self.stage(folders, file, contents)?;
        publish(staged, &path, || Ok(()))
    }

    /// Write a file only if it still holds `expected`, as [`Folder::read`]
    /// returned it: `None` when the file did not exist.
    ///
    /// The comparison is the last step before the file is replaced. Other
    /// programs, such as an editor, can still save in between. Hold
    /// [`Storage::lock`](crate::Storage::lock) to exclude processes that take
    /// the same lock.
    ///
    /// # Errors
    /// Returns [`Error::Changed`] when the file holds something else, and every
    /// error of [`Folder::write`].
    pub fn replace(&self, name: &str, contents: &[u8], expected: Option<&[u8]>) -> Result<()> {
        let (folders, file) = split(name)?;
        let (path, staged) = self.stage(folders, file, contents)?;
        publish(staged, &path, || {
            if self.read(name)?.as_deref() == expected {
                Ok(())
            } else {
                Err(Error::Changed(path.clone()))
            }
        })
    }

    /// Delete a file and return whether it existed.
    ///
    /// # Errors
    /// Returns [`Error::Unavailable`], [`Error::Linked`], [`Error::NotFile`],
    /// [`Error::NotFolder`] and filesystem errors.
    pub fn remove(&self, name: &str) -> Result<bool> {
        let Some(path) = self.find_file(name)? else {
            return self.nothing(false);
        };
        if remove_file(&path)? {
            Ok(true)
        } else {
            self.nothing(false)
        }
    }

    /// The names of the files directly inside `folder`, in alphabetical order.
    /// Pass `""` for this folder itself. A missing folder holds no files.
    ///
    /// A page starts after the name `after`, or with the first name for
    /// `None`. Folders, links and names this library would not write are left
    /// out.
    ///
    /// # Errors
    /// Returns [`Error::Unavailable`], [`Error::Linked`], [`Error::NotFolder`]
    /// and filesystem errors.
    pub fn list(&self, folder: &str, after: Option<&str>, limit: PageLimit) -> Result<Page> {
        let mut names = Collector::new(after, limit)?;
        self.collect(folder, &mut names, |_| Ok(true))?;
        Ok(names.finish())
    }

    /// Add the names [`Folder::list`] returns, if `include` accepts the whole
    /// name of the file.
    pub(crate) fn collect(
        &self,
        folder: &str,
        names: &mut Collector<'_>,
        include: impl Fn(&str) -> Result<bool>,
    ) -> Result<()> {
        if !folder.is_empty() {
            name::path(folder)?;
        }
        let Some(path) = self.find(folder)? else {
            return self.nothing(());
        };
        for entry in fs::read_dir(&path).map_err(at(&path))? {
            let entry = entry.map_err(at(&path))?;
            if let Ok(name) = entry.file_name().into_string()
                && name::is_segment(&name)
                && entry.file_type().map_err(at(&path))?.is_file()
                && include(&join(folder, &name))?
            {
                names.add(name);
            }
        }
        Ok(())
    }

    /// Whether a file exists.
    pub(crate) fn holds(&self, name: &str) -> Result<bool> {
        let found = self.find_file(name)?.is_some();
        self.nothing(found)
    }

    /// Every file in this folder and the ones inside it that the library could
    /// have written, in alphabetical order.
    ///
    /// # Errors
    /// Returns [`Error::Linked`] for a link with such a name, because its
    /// destination would be left out.
    pub(crate) fn all(&self) -> Result<Vec<String>> {
        let mut files = Vec::new();
        self.walk(|name, path| {
            if name::path(name).is_ok() && file_exists(path)? {
                files.push(name.to_owned());
            }
            Ok(())
        })?;
        files.sort();
        Ok(files)
    }

    /// Visit the name and path of everything that isn't a folder, in this
    /// folder and the ones the library could have made. Names the library
    /// wouldn't write are included.
    pub(crate) fn walk(&self, mut visit: impl FnMut(&str, &Path) -> Result<()>) -> Result<()> {
        let mut folders = vec![String::new()];
        while let Some(folder) = folders.pop() {
            let Some(path) = self.find(&folder)? else {
                continue;
            };
            for entry in fs::read_dir(&path).map_err(at(&path))? {
                let entry = entry.map_err(at(&path))?;
                let Ok(file) = entry.file_name().into_string() else {
                    continue;
                };
                let name = join(&folder, &file);
                if !entry.file_type().map_err(at(&path))?.is_dir() {
                    visit(&name, &entry.path())?;
                } else if name::path(&name).is_ok() {
                    folders.push(name);
                }
            }
        }
        self.nothing(())
    }

    /// Read one of the library's own files. Their names start with a dot, so no
    /// application can read, list or replace them.
    pub(crate) fn read_own(&self, name: &str) -> Result<Option<Vec<u8>>> {
        let path = self.path.join(name);
        if self.exists()? && file_exists(&path)? {
            read_file(&path)
        } else {
            Ok(None)
        }
    }

    pub(crate) fn write_own(&self, name: &str, contents: &[u8]) -> Result<()> {
        let (path, staged) = self.stage("", name, contents)?;
        publish(staged, &path, || Ok(()))
    }

    pub(crate) fn remove_own(&self, name: &str) -> Result<()> {
        let path = self.path.join(name);
        if self.exists()? && file_exists(&path)? {
            remove_file(&path)?;
        }
        Ok(())
    }

    /// Create each folder in the trusted name `folders` and return the last
    /// one, which is this folder for `""`.
    pub(crate) fn create(&self, folders: &str) -> Result<PathBuf> {
        let mut path = self.prepare()?.to_path_buf();
        for folder in Path::new(folders) {
            path.push(folder);
            if !folder_exists(&path)? {
                create_folders(&path).map_err(at(&path))?;
            }
        }
        Ok(path)
    }

    /// The folder with the checked name `folders`, or `None` when it or one
    /// above it is missing.
    fn find(&self, folders: &str) -> Result<Option<PathBuf>> {
        if !self.exists()? {
            return Ok(None);
        }
        let mut path = self.path.clone();
        for folder in Path::new(folders) {
            path.push(folder);
            if !folder_exists(&path)? {
                return Ok(None);
            }
        }
        Ok(Some(path))
    }

    /// The path of an existing file, or `None` when it is missing.
    fn find_file(&self, name: &str) -> Result<Option<PathBuf>> {
        let (folders, file) = split(name)?;
        let Some(folder) = self.find(folders)? else {
            return Ok(None);
        };
        let path = folder.join(file);
        Ok(file_exists(&path)?.then_some(path))
    }

    /// Whether the folder exists, following a link the user made.
    fn exists(&self) -> Result<bool> {
        match fs::metadata(&self.path) {
            Ok(metadata) if metadata.is_dir() => Ok(true),
            Ok(_) => Err(Error::NotFolder(self.path.clone())),
            Err(error) if missing(&error) => {
                check_absence(&self.path)?;
                Ok(false)
            }
            Err(error) => Err(at(&self.path)(error)),
        }
    }

    /// Return the result for something missing, unless it is missing because
    /// the whole folder became unavailable after the operation started.
    fn nothing<T>(&self, result: T) -> Result<T> {
        self.exists()?;
        Ok(result)
    }

    /// Write the contents beside their destination, without publishing them.
    fn stage(
        &self,
        folders: &str,
        file: &str,
        contents: &[u8],
    ) -> Result<(PathBuf, NamedTempFile)> {
        if contents.len() as u64 > MAX_FILE_BYTES {
            return Err(Error::TooLarge(self.path.join(folders).join(file)));
        }
        let folder = self.create(folders)?;
        let path = folder.join(file);
        file_exists(&path)?;
        // Created private to the user. The leading dot keeps it out of `list`,
        // also when a crash leaves it behind.
        let mut staged = tempfile::Builder::new()
            .prefix(".storage-")
            .tempfile_in(&folder)
            .map_err(at(&path))?;
        staged
            .write_all(contents)
            .and_then(|()| flush(staged.as_file()))
            .map_err(at(&path))?;
        Ok((path, staged))
    }
}

/// Read a whole file, or `None` when it is gone.
pub(crate) fn read_file(path: &Path) -> Result<Option<Vec<u8>>> {
    let file = match without_following(OpenOptions::new().read(true)).open(path) {
        Ok(file) => file,
        Err(error) if missing(&error) => return Ok(None),
        Err(error) => return Err(at(path)(error)),
    };
    let mut contents = Vec::new();
    // One byte past the limit shows that the file is larger.
    file.take(MAX_FILE_BYTES + 1)
        .read_to_end(&mut contents)
        .map_err(at(path))?;
    if contents.len() as u64 > MAX_FILE_BYTES {
        return Err(Error::TooLarge(path.to_path_buf()));
    }
    Ok(Some(contents))
}

/// Delete a file and return whether it was there.
pub(crate) fn remove_file(path: &Path) -> Result<bool> {
    match fs::remove_file(path) {
        Ok(()) => {
            flush_folder_of(path);
            Ok(true)
        }
        Err(error) if missing(&error) => Ok(false),
        Err(error) => Err(at(path)(error)),
    }
}

/// Check a file name and split it into its folders, which may be `""`, and its
/// last part.
fn split(name: &str) -> Result<(&str, &str)> {
    let name = name::path(name)?;
    Ok(name.rsplit_once('/').unwrap_or(("", name)))
}

/// The name of `file` inside `folder`, which may be `""`.
fn join(folder: &str, file: &str) -> String {
    if folder.is_empty() {
        file.to_owned()
    } else {
        format!("{folder}/{file}")
    }
}

/// Tell a folder that was never created from one that cannot be reached: a
/// link to it, or to a folder above it, leads nowhere, or a file is in the way.
fn check_absence(path: &Path) -> Result<()> {
    for path in path.ancestors() {
        match kind(path)? {
            None => {}
            Some(kind) if kind.is_symlink() && !path.exists() => {
                return Err(Error::Unavailable(path.to_path_buf()));
            }
            Some(_) if path.is_dir() => break,
            Some(_) => return Err(Error::NotFolder(path.to_path_buf())),
        }
    }
    Ok(())
}

/// Whether nothing exists at the path that failed. Unix reports a file where a
/// folder should be as a separate error, and Windows as a missing path.
fn missing(error: &io::Error) -> bool {
    matches!(error.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory)
}

/// The type of the entry at `path`, without following a link.
fn kind(path: &Path) -> Result<Option<FileType>> {
    match fs::symlink_metadata(path) {
        Ok(metadata) => Ok(Some(metadata.file_type())),
        Err(error) if missing(&error) => Ok(None),
        Err(error) => Err(at(path)(error)),
    }
}

fn folder_exists(path: &Path) -> Result<bool> {
    match kind(path)? {
        None => Ok(false),
        Some(kind) if kind.is_dir() => Ok(true),
        Some(kind) if kind.is_symlink() => Err(Error::Linked(path.to_path_buf())),
        Some(_) => Err(Error::NotFolder(path.to_path_buf())),
    }
}

pub(crate) fn file_exists(path: &Path) -> Result<bool> {
    match kind(path)? {
        None => Ok(false),
        Some(kind) if kind.is_file() => Ok(true),
        Some(kind) if kind.is_symlink() => Err(Error::Linked(path.to_path_buf())),
        Some(_) => Err(Error::NotFile(path.to_path_buf())),
    }
}

/// Create missing folders, private to the user. Windows passes on the
/// permissions of the folder above, which are private in the user's profile.
fn create_folders(path: &Path) -> io::Result<()> {
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(path)
}

/// Refuse a link, and don't wait on a pipe, that replaced a checked file.
pub(crate) fn without_following(options: &mut OpenOptions) -> &mut OpenOptions {
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    options
}

/// Rename the staged file over its destination if `check`, which runs right
/// before each attempt, allows it. Dropping the file after a failure deletes it.
fn publish(mut staged: NamedTempFile, path: &Path, check: impl Fn() -> Result<()>) -> Result<()> {
    let started = Instant::now();
    loop {
        check()?;
        match staged.persist(path) {
            Ok(_) => break,
            Err(failed) if is_in_use(&failed.error) && started.elapsed() < PATIENCE => {
                staged = failed.file;
                thread::sleep(RETRY);
            }
            Err(failed) => return Err(at(path)(failed.error)),
        }
    }
    flush_folder_of(path);
    Ok(())
}

/// Windows refuses to replace a file while a program has it open, such as a
/// reader, a virus scanner or a sync client. Most close it again at once.
fn is_in_use(error: &io::Error) -> bool {
    // ERROR_ACCESS_DENIED and ERROR_SHARING_VIOLATION.
    cfg!(windows) && matches!(error.raw_os_error(), Some(5 | 32))
}

/// Flush to the drive. macOS gets `fsync`, because `File::sync_all` also
/// empties the drive's cache and waits for every other process doing so.
fn flush(file: &File) -> io::Result<()> {
    #[cfg(target_os = "macos")]
    {
        rustix::fs::fsync(file).map_err(io::Error::from)
    }
    #[cfg(not(target_os = "macos"))]
    {
        file.sync_all()
    }
}

/// Make the rename or removal of `file` survive a power loss where the
/// filesystem can. The change is already visible, so a filesystem that cannot
/// flush a folder, as some synced ones, is not a failure.
fn flush_folder_of(file: &Path) {
    #[cfg(unix)]
    if let Some(folder) = file.parent()
        && let Ok(folder) = File::open(folder)
    {
        let _flushed = flush(&folder);
    }
    // Windows cannot open a folder as a file.
    #[cfg(not(unix))]
    let _ = file;
}
