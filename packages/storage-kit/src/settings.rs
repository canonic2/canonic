//! Settings that can move to a folder another program syncs.
//!
//! The folder on this computer stays the start of every move. While settings
//! are elsewhere it holds the last copy this computer has seen, for when the
//! other folder can't be reached.

mod conflicts;
mod moving;

pub use conflicts::{Conflict, Keep};
pub use moving::{Comparison, Prefer};

use crate::{Error, Folder, Lock, Page, PageLimit, Result, lock::LOCKS, name, page::Collector};
use std::{
    path::{Path, PathBuf},
    time::Duration,
};

/// Holds the path of the folder settings moved to. It is in the state folder,
/// because the path differs between computers.
const LOCATION: &str = ".settings-location";
/// Shows that a shared folder is the one settings moved to, and not an empty
/// mount point or a folder that hasn't been synced yet.
const MARKER: &str = ".storage";
/// A folder in the shared one with an empty file for each setting that was
/// removed. Without it, a setting that is missing counts as one that a service
/// hasn't downloaded yet.
const REMOVED: &str = ".removed";
/// The lock that moves and changes hold.
const MOVING: &str = ".settings";
const WAIT: Duration = Duration::from_secs(5);

/// The user's choices, in one folder on this computer or in a shared one.
///
/// Every operation looks up where settings are, so a running program notices a
/// move. File names follow the rules of [`Folder`]. An invalid name returns
/// [`Error::InvalidName`] from every method.
#[derive(Clone, Debug)]
pub struct Settings {
    local: Folder,
    state: Folder,
}

/// Where settings are.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Location {
    /// On this computer, in [`Settings::path`].
    Local,
    /// In a folder chosen with [`Settings::move_to`].
    Shared(PathBuf),
    /// In a chosen folder that can't be reached now. Reads return the last copy
    /// this computer has seen, and changes are refused.
    Offline(PathBuf),
}

impl Settings {
    pub(crate) fn new(local: Folder, state: Folder) -> Self {
        Self { local, state }
    }

    /// The settings folder on this computer. After a move it holds the last
    /// copy, so use [`Settings::location`] to tell the user where settings are.
    #[must_use]
    pub fn path(&self) -> &Path {
        self.local.path()
    }

    /// Where settings are, and whether that folder can be reached now.
    ///
    /// # Errors
    /// Returns [`Error::Damaged`] when the saved location can't be understood,
    /// and filesystem errors.
    pub fn location(&self) -> Result<Location> {
        Ok(match self.shared()? {
            None => Location::Local,
            Some(shared) if is_reachable(&shared) => Location::Shared(shared.path().to_path_buf()),
            Some(shared) => Location::Offline(shared.path().to_path_buf()),
        })
    }

    /// Read a file, or `None` when it does not exist.
    ///
    /// When a shared folder can't be reached, or lacks a file nobody removed,
    /// this returns the last copy seen on this computer. To change what you
    /// read, use [`Settings::replace`], which refuses a copy that is behind.
    ///
    /// # Errors
    /// Returns [`Error::Unavailable`] rather than `None` when the folder can't
    /// be reached and this computer has no copy, and the errors of
    /// [`Settings::location`] and [`Folder::read`].
    pub fn read(&self, name: &str) -> Result<Option<Vec<u8>>> {
        let Some(shared) = self.shared()? else {
            return self.local.read(name);
        };
        let contents = match reach(&shared, |shared| Found::read(shared, name))? {
            Some(Found::Contents(contents)) => Some(contents),
            Some(Found::Removed) => None,
            Some(Found::Nothing) => return self.local.read(name),
            None => {
                let copy = self.local.read(name)?;
                return copy.ok_or_else(|| unavailable(&shared)).map(Some);
            }
        };
        if !matches!(self.local.read(name), Ok(copy) if copy == contents) {
            self.remember(name);
        }
        Ok(contents)
    }

    /// Write a file, replacing any existing contents, as [`Folder::write`]
    /// does.
    ///
    /// # Errors
    /// Returns [`Error::Unavailable`] when a shared folder can't be reached,
    /// [`Error::Busy`] while another process changes settings, and the errors of
    /// [`Settings::location`] and [`Folder::write`].
    pub fn write(&self, name: &str, contents: &[u8]) -> Result<()> {
        self.change(name, |folder| folder.write(name, contents))
    }

    /// Write a file only if it still holds `expected`, as [`Folder::replace`]
    /// does.
    ///
    /// # Errors
    /// Returns [`Error::Changed`] when the file holds something else, and every
    /// error of [`Settings::write`].
    pub fn replace(&self, name: &str, contents: &[u8], expected: Option<&[u8]>) -> Result<()> {
        self.change(name, |folder| folder.replace(name, contents, expected))
    }

    /// Delete a file and return whether it existed.
    ///
    /// # Errors
    /// Returns [`Error::Unavailable`] when a shared folder can't be reached,
    /// [`Error::Busy`] while another process changes settings, and the errors of
    /// [`Settings::location`] and [`Folder::remove`].
    pub fn remove(&self, name: &str) -> Result<bool> {
        self.change(name, |folder| {
            if folder.path() == self.path() {
                return folder.remove(name);
            }
            let existed = folder.holds(name)? || self.local.holds(name)?;
            if existed {
                // First, so that other computers never see the file missing
                // without a reason.
                Removed::of(folder).add(name)?;
                folder.remove(name)?;
            }
            Ok(existed)
        })
    }

    /// The names of the files directly inside `folder`, as [`Folder::list`]
    /// returns them, including the copies that [`Settings::read`] returns.
    ///
    /// # Errors
    /// Returns the errors of [`Settings::location`] and [`Folder::list`].
    pub fn list(&self, folder: &str, after: Option<&str>, limit: PageLimit) -> Result<Page> {
        if let Some(shared) = self.shared()?
            && let Some(page) = reach(&shared, |shared| {
                let mut names = Collector::new(after, limit)?;
                shared.collect(folder, &mut names, |_| Ok(true))?;
                let removed = Removed::of(shared);
                self.local
                    .collect(folder, &mut names, |name| Ok(!removed.holds(name)?))?;
                Ok(names.finish())
            })?
        {
            return Ok(page);
        }
        self.local.list(folder, after, limit)
    }

    /// The folder settings moved to, or `None` while they are on this computer.
    fn shared(&self) -> Result<Option<Folder>> {
        let Some(saved) = self.state.read_own(LOCATION)? else {
            return Ok(None);
        };
        let path = String::from_utf8(saved)
            .ok()
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
            .ok_or_else(|| Error::Damaged(self.state.path().join(LOCATION)))?;
        Ok(Some(Folder::new(path)))
    }

    /// As [`Self::shared`], with an error when that folder can't be reached.
    fn reachable(&self) -> Result<Option<Folder>> {
        match self.shared()? {
            Some(shared) if !is_reachable(&shared) => Err(unavailable(&shared)),
            shared => Ok(shared),
        }
    }

    /// Change a file where settings are, then update this computer's copy.
    fn change<T>(&self, name: &str, work: impl FnOnce(&Folder) -> Result<T>) -> Result<T> {
        // Taking the lock creates a folder, so an invalid name stops here.
        name::path(name)?;
        let _moving = self.hold(WAIT)?;
        let Some(shared) = self.reachable()? else {
            return work(&self.local);
        };
        let result = work(&shared);
        // Also after a removal that failed.
        let corrected = shared.holds(name).and_then(|there| {
            if there {
                Removed::of(&shared).clear(name)
            } else {
                Ok(())
            }
        });
        let result = result?;
        corrected?;
        // If a drive was disconnected meanwhile, the change went to a new folder
        // in its place.
        if !is_reachable(&shared) {
            return Err(unavailable(&shared));
        }
        // The setting is saved. A copy that is behind is corrected by a read.
        let _updated = self.update(&shared, name);
        Ok(result)
    }

    /// Update this computer's copy after a read, unless another process is
    /// changing settings. The file is read again, because it can have changed.
    fn remember(&self, name: &str) {
        if let Ok(_moving) = self.hold(Duration::ZERO)
            && let Ok(Some(shared)) = self.shared()
        {
            let _updated = self.update(&shared, name);
        }
    }

    /// Make this computer's copy of a file equal to the shared one. Returns
    /// `false` if the copy stays because that one can't be reached. Hold the
    /// lock around this.
    fn update(&self, shared: &Folder, name: &str) -> Result<bool> {
        match reach(shared, |shared| Found::read(shared, name))? {
            None => return Ok(false),
            Some(Found::Contents(contents)) => {
                if self.local.read(name)?.as_ref() != Some(&contents) {
                    self.local.write(name, &contents)?;
                }
            }
            Some(Found::Removed) => {
                self.local.remove(name)?;
            }
            Some(Found::Nothing) => return Ok(!self.local.holds(name)?),
        }
        Ok(true)
    }

    fn hold(&self, wait: Duration) -> Result<Lock> {
        Lock::acquire(&self.state.create(LOCKS)?, MOVING, wait).map_err(|error| match error {
            Error::Busy(_) => Error::Busy("the settings folder".to_owned()),
            error => error,
        })
    }
}

/// What a shared folder holds for one setting.
enum Found {
    Contents(Vec<u8>),
    /// Somebody removed it.
    Removed,
    /// It never existed, or a service hasn't downloaded it yet.
    Nothing,
}

impl Found {
    fn read(shared: &Folder, name: &str) -> Result<Self> {
        Ok(match shared.read(name)? {
            Some(contents) => Self::Contents(contents),
            None if Removed::of(shared).holds(name)? => Self::Removed,
            None => Self::Nothing,
        })
    }
}

/// The records of removed settings in a shared folder. They take checked names.
struct Removed(Folder);

impl Removed {
    fn of(shared: &Folder) -> Self {
        Self(Folder::new(shared.path().join(REMOVED)))
    }

    /// Records are all in one folder, so that one for `logins` isn't in the way
    /// of one for `logins/bank.json`. No name has a `+`.
    fn file(name: &str) -> String {
        name.replace('/', "+")
    }

    fn holds(&self, name: &str) -> Result<bool> {
        Ok(self.0.read_own(&Self::file(name))?.is_some())
    }

    fn add(&self, name: &str) -> Result<()> {
        self.0.write_own(&Self::file(name), b"")
    }

    fn clear(&self, name: &str) -> Result<()> {
        self.0.remove_own(&Self::file(name))
    }
}

fn unavailable(shared: &Folder) -> Error {
    Error::Unavailable(shared.path().to_path_buf())
}

/// Whether settings are in this folder now. Reading the marker also notices a
/// folder that the system doesn't let this program open.
fn is_reachable(shared: &Folder) -> bool {
    matches!(shared.read_own(MARKER), Ok(Some(_)))
}

/// Read from a shared folder, or return `None` when it can't be reached. It is
/// checked again afterwards, so a folder that disappears meanwhile doesn't look
/// empty.
fn reach<T>(shared: &Folder, read: impl FnOnce(&Folder) -> Result<T>) -> Result<Option<T>> {
    if !is_reachable(shared) {
        return Ok(None);
    }
    match read(shared) {
        // A sync service also fails this way for a file it hasn't downloaded.
        Err(Error::Io { .. } | Error::Unavailable(_)) => Ok(None),
        Err(error) => Err(error),
        Ok(value) => Ok(is_reachable(shared).then_some(value)),
    }
}
