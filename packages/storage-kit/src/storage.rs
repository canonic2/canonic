//! Which folder holds each kind of file on each platform.

use crate::{Error, Folder, Lock, Result, Settings, lock::LOCKS, name};
use std::{path::Path, time::Duration};

/// One application's per-user folders.
///
/// Creating this value touches no files. A folder appears when something is
/// first written to it.
#[derive(Clone, Debug)]
pub struct Storage {
    settings: Settings,
    data: Folder,
    state: Folder,
    cache: Folder,
    runtime: Folder,
}

impl Storage {
    /// The signed-in user's folders for the application called `app`.
    ///
    /// `app` names the folders, so keep it the same between releases. Use
    /// lowercase letters, digits, `.`, `-` and `_`.
    ///
    /// # Errors
    /// Returns [`Error::InvalidName`] for a name some platform cannot use,
    /// [`Error::NoHome`] when the system reports no folder for this user and
    /// [`Error::SharedSettings`] when the user's environment puts another
    /// folder inside the settings folder.
    pub fn for_user(app: &str) -> Result<Self> {
        Self::of_user(name::segment(app)?)
            .ok_or(Error::NoHome)?
            .with_separate_settings()
    }

    /// Keep every folder under `root`, for tests, portable installations and
    /// an explicit location the user chose.
    ///
    /// A missing root looks like a first use. If it is on a drive that can be
    /// disconnected, check that the drive is there first.
    pub fn under(root: impl AsRef<Path>) -> Self {
        let root = root.as_ref();
        let state = Folder::new(root.join("state"));
        Self {
            settings: Settings::new(Folder::new(root.join("settings")), state.clone()),
            data: Folder::new(root.join("data")),
            state,
            cache: Folder::new(root.join("cache")),
            runtime: Folder::new(root.join("run")),
        }
    }

    /// Choices the user made and would want on another computer. Keep secrets
    /// and machine-specific paths out: the user can move settings to a folder
    /// that is synced.
    #[must_use]
    pub fn settings(&self) -> &Settings {
        &self.settings
    }

    /// Content the application keeps for the user, such as databases and
    /// downloaded tools.
    #[must_use]
    pub fn data(&self) -> &Folder {
        &self.data
    }

    /// Facts about this computer that must not travel: approvals, history,
    /// logs and locks.
    #[must_use]
    pub fn state(&self) -> &Folder {
        &self.state
    }

    /// Files the application can create again. The system or the user may
    /// delete them at any time.
    #[must_use]
    pub fn cache(&self) -> &Folder {
        &self.cache
    }

    /// Sockets and process files that matter only while something runs. Linux
    /// usually empties this folder when the user signs out.
    #[must_use]
    pub fn runtime(&self) -> &Folder {
        &self.runtime
    }

    /// Exclude other processes that take the lock `name`, waiting up to `wait`
    /// for the current holder.
    ///
    /// Take it around reading a file, changing it and writing it back. Locks
    /// live in [`Storage::state`], so they are never synced.
    ///
    /// # Errors
    /// Returns [`Error::Busy`] when the wait ends, [`Error::InvalidName`] for a
    /// name some platform cannot use, and the errors of creating a folder in
    /// [`Storage::state`].
    pub fn lock(&self, name: &str, wait: Duration) -> Result<Lock> {
        let name = name::segment(name)?;
        // No file name starts with `.`, so an application cannot delete a lock
        // that another process holds.
        Lock::acquire(&self.state.create(LOCKS)?, name, wait)
    }

    fn with_separate_settings(self) -> Result<Self> {
        let settings = self.settings.path();
        let others = [&self.data, &self.state, &self.cache, &self.runtime];
        if others
            .iter()
            .any(|other| other.path().starts_with(settings))
        {
            return Err(Error::SharedSettings(settings.to_path_buf()));
        }
        Ok(self)
    }

    #[cfg(target_os = "macos")]
    fn of_user(app: &str) -> Option<Self> {
        // One folder holds everything but the cache, so settings need their own.
        Some(Self {
            cache: Folder::new(dirs::cache_dir()?.join(app)),
            ..Self::under(dirs::config_dir()?.join(app))
        })
    }

    #[cfg(windows)]
    fn of_user(app: &str) -> Option<Self> {
        let local = Self::under(dirs::data_local_dir()?.join(app));
        let settings = Folder::new(dirs::config_dir()?.join(app));
        Some(Self {
            settings: Settings::new(settings, local.state.clone()),
            ..local
        })
    }

    #[cfg(not(any(target_os = "macos", windows)))]
    fn of_user(app: &str) -> Option<Self> {
        let state = Folder::new(dirs::state_dir()?.join(app));
        let settings = Folder::new(dirs::config_dir()?.join(app));
        Some(Self {
            settings: Settings::new(settings, state.clone()),
            data: Folder::new(dirs::data_local_dir()?.join(app)),
            cache: Folder::new(dirs::cache_dir()?.join(app)),
            // No session folder without a login session, such as in a container.
            runtime: Folder::new(
                dirs::runtime_dir()
                    .map_or_else(|| state.path().join(".run"), |base| base.join(app)),
            ),
            state,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::{Error, Folder, Storage};

    #[test]
    fn settings_that_hold_another_folder_are_refused() {
        let separate = Storage::under("/acme");
        assert!(separate.clone().with_separate_settings().is_ok());
        for state in ["/acme/settings", "/acme/settings/state"] {
            let shared = Storage {
                state: Folder::new(state.into()),
                ..separate.clone()
            };
            assert!(matches!(
                shared.with_separate_settings(),
                Err(Error::SharedSettings(_))
            ));
        }
    }
}
