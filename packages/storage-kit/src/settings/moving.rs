//! Moving settings: copy, check the copy, then switch. A failure before the
//! switch leaves settings where they were.

use super::{LOCATION, MARKER, Removed, Settings, WAIT, is_reachable, reach, unavailable};
use crate::{Error, Folder, Result};
use std::{
    collections::BTreeSet,
    fs,
    path::{Component, Path, PathBuf},
};

/// Explains the marker to someone who finds it.
const NOTE: &[u8] = b"An application keeps its settings in this folder. It needs this file to \
recognize the folder.\n";

/// Which version of a setting to keep when both folders have a different one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "command", derive(clap::ValueEnum))]
pub enum Prefer {
    /// The one in use now.
    Current,
    /// The one already in the chosen folder.
    Chosen,
}

/// How the settings in use differ from the ones already in another folder.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Comparison {
    /// Files only among the settings in use. A move copies them.
    pub copied: Vec<String>,
    /// Files only in the other folder. A move adds them to the settings in use.
    pub added: Vec<String>,
    /// Files with different contents. A move needs a [`Prefer`] for them.
    pub different: Vec<String>,
}

impl Settings {
    /// Compare the settings in use with what `folder` holds. For settings that
    /// can't be reached, this uses the last copy on this computer.
    ///
    /// # Errors
    /// Returns [`Error::InvalidFolder`] for a folder settings can't move to,
    /// [`Error::Busy`] while another process changes settings, and the errors
    /// of reading both folders.
    pub fn compare(&self, folder: &Path) -> Result<Comparison> {
        let target = self.target(folder)?;
        let _moving = self.hold(WAIT)?;
        self.refresh(true)?;
        self.compare_copy(&target)
    }

    /// Move settings to `folder`, which needs to be used for nothing else. It
    /// is created if it is missing, so check first that the synced folder or
    /// drive above it is there.
    ///
    /// Settings that are already in `folder` are joined with the ones in use.
    /// The earlier folder keeps its files.
    ///
    /// # Errors
    /// Returns [`Error::Different`] when both folders have a different version
    /// of a setting and `prefer` is `None`, [`Error::InvalidFolder`] for a
    /// relative path or a folder that holds, or is in, the application's
    /// settings or state, [`Error::Unavailable`] when the settings in use can't
    /// be reached, [`Error::Changed`] when a file appears in `folder`
    /// meanwhile, [`Error::Busy`] while another process changes settings, and
    /// the errors of reading and writing both folders.
    pub fn move_to(&self, folder: &Path, prefer: Option<Prefer>) -> Result<()> {
        self.join(folder, prefer, false, None)
    }

    /// As [`Settings::move_to`], but for settings that can't be reached, move
    /// the last copy this computer has seen. Changes made elsewhere since then
    /// are not in it, so let the user decide.
    ///
    /// # Errors
    /// Returns the errors of [`Settings::move_to`], except
    /// [`Error::Unavailable`] for the settings in use.
    pub fn move_last_copy_to(&self, folder: &Path, prefer: Option<Prefer>) -> Result<()> {
        self.join(folder, prefer, true, None)
    }

    /// Move to `folder`. With `reviewed`, only if the comparison a person
    /// agreed to still holds.
    pub(crate) fn join(
        &self,
        folder: &Path,
        prefer: Option<Prefer>,
        last_copy: bool,
        reviewed: Option<&Comparison>,
    ) -> Result<()> {
        let target = self.target(folder)?;
        let _moving = self.hold(WAIT)?;
        self.refresh(last_copy)?;
        if let Some(shared) = self.shared()?
            && shared.path() == folder
            && is_reachable(&shared)
        {
            return Ok(());
        }
        let found = self.compare_copy(&target)?;
        if reviewed.is_some_and(|reviewed| *reviewed != found) {
            return Err(Error::Changed(folder.to_path_buf()));
        }
        let replaced = match prefer {
            None if !found.different.is_empty() => return Err(Error::Different(found.different)),
            Some(Prefer::Current) => found.different,
            None | Some(Prefer::Chosen) => Vec::new(),
        };
        for name in &found.copied {
            copy(&self.local, &target, name, None)?;
        }
        for name in &replaced {
            let there = target.read(name)?;
            copy(&self.local, &target, name, there.as_deref())?;
        }
        target.write_own(MARKER, NOTE)?;
        self.state
            .write_own(LOCATION, folder.as_os_str().as_encoded_bytes())?;
        // Settings have moved. A copy that is behind is corrected by reads.
        let _refreshed = self.refresh(true);
        Ok(())
    }

    /// Bring settings back to [`Settings::path`]. The shared folder keeps its
    /// files for other computers.
    ///
    /// # Errors
    /// Returns [`Error::Unavailable`] when a setting in the shared folder can't
    /// be reached, [`Error::Busy`] while another process changes settings, and
    /// the errors of reading and writing both folders.
    pub fn move_back(&self) -> Result<()> {
        self.leave(false)
    }

    /// As [`Settings::move_back`], but for settings that can't be reached,
    /// continue with the last copy this computer has seen. Changes made
    /// elsewhere since then are not in it, so let the user decide.
    ///
    /// # Errors
    /// Returns the errors of [`Settings::move_back`], except
    /// [`Error::Unavailable`].
    pub fn use_last_copy(&self) -> Result<()> {
        self.leave(true)
    }

    fn leave(&self, last_copy: bool) -> Result<()> {
        let _moving = self.hold(WAIT)?;
        self.refresh(last_copy)?;
        self.state.remove_own(LOCATION)
    }

    /// Compare this computer's copy with `target`.
    fn compare_copy(&self, target: &Folder) -> Result<Comparison> {
        // The folder in use is set up again when its marker is missing. What
        // was removed there has to stay removed.
        if self
            .shared()?
            .is_some_and(|shared| shared.path() == target.path())
        {
            for name in self.local.all()? {
                if !target.holds(&name)? && Removed::of(target).holds(&name)? {
                    self.local.remove(&name)?;
                }
            }
        }
        compare(&self.local, target)
    }

    /// Check a folder that settings could move to.
    fn target(&self, folder: &Path) -> Result<Folder> {
        let invalid = || Error::InvalidFolder(folder.to_path_buf());
        // The location is saved as text, which a path doesn't have to be.
        if !folder.is_absolute() || folder.to_str().is_none() {
            return Err(invalid());
        }
        let chosen = real(folder).ok_or_else(invalid)?;
        for own in [&self.local, &self.state] {
            let own = real(own.path()).ok_or_else(invalid)?;
            if own.starts_with(&chosen) || chosen.starts_with(&own) {
                return Err(invalid());
            }
        }
        Ok(Folder::new(folder.to_path_buf()))
    }

    /// Bring this computer's copy up to date with the shared folder. What can't
    /// be reached is an error, or stays as it is with `last_copy`.
    fn refresh(&self, last_copy: bool) -> Result<()> {
        let Some(shared) = self.shared()? else {
            return Ok(());
        };
        let there = reach(&shared, Folder::all)?;
        let mut complete = there.is_some();
        let names: BTreeSet<_> = there
            .into_iter()
            .flatten()
            .chain(self.local.all()?)
            .collect();
        for name in names {
            complete &= self.update(&shared, &name)?;
        }
        if complete || last_copy {
            Ok(())
        } else {
            Err(unavailable(&shared))
        }
    }
}

/// Where a path leads once links are followed, for comparison only. It is in
/// lowercase, because many filesystems ignore case. `None` if the part that
/// doesn't exist yet goes up again.
fn real(path: &Path) -> Option<PathBuf> {
    path.ancestors().find_map(|existing| {
        let real = fs::canonicalize(existing).ok()?;
        let rest = path.strip_prefix(existing).ok()?;
        rest.components()
            .all(|part| part != Component::ParentDir)
            .then(|| PathBuf::from(real.join(rest).to_string_lossy().to_lowercase()))
    })
}

fn compare(current: &Folder, chosen: &Folder) -> Result<Comparison> {
    let mut found = Comparison::default();
    let ours = current.all()?;
    for name in &ours {
        match chosen.read(name)? {
            None => found.copied.push(name.clone()),
            other if other == current.read(name)? => {}
            Some(_) => found.different.push(name.clone()),
        }
    }
    for name in chosen.all()? {
        if ours.binary_search(&name).is_err() {
            found.added.push(name);
        }
    }
    Ok(found)
}

/// Copy one file over the contents `there`, and read it back.
fn copy(from: &Folder, to: &Folder, name: &str, there: Option<&[u8]>) -> Result<()> {
    let Some(contents) = from.read(name)? else {
        return Ok(());
    };
    to.replace(name, &contents, there)?;
    if to.read(name)?.as_ref() != Some(&contents) {
        return Err(Error::Changed(to.path().join(name)));
    }
    Removed::of(to).clear(name)
}
