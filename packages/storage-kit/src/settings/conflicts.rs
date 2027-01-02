//! Second copies that sync services make when a file changed in two places.

use super::Settings;
use crate::{
    Error, Result,
    folder::{file_exists, read_file, remove_file},
    name,
};
use std::{
    fs,
    path::{Path, PathBuf},
    time::SystemTime,
};

/// A setting and the second copy a sync service made of it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Conflict {
    name: String,
    copy: PathBuf,
    /// The setting and the copy as they were found, so that neither is replaced
    /// or deleted once it holds something else.
    seen: [Option<Stamp>; 2],
}

/// The size and time of a file. They change with its contents.
type Stamp = (u64, SystemTime);

/// Which side of a [`Conflict`] to keep. The other one is deleted.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "command", derive(clap::ValueEnum))]
pub enum Keep {
    /// The setting in use.
    Setting,
    /// The second copy.
    Copy,
}

impl Conflict {
    /// The setting's name, for [`Settings::read`].
    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }

    /// The path of the second copy.
    #[must_use]
    pub fn copy(&self) -> &Path {
        &self.copy
    }

    /// The path of the setting, which is beside its copy.
    pub(crate) fn setting(&self) -> PathBuf {
        self.copy.with_file_name(split(&self.name).1)
    }

    fn stamps(&self) -> [Option<Stamp>; 2] {
        [self.setting(), self.copy.clone()].map(|path| {
            let file = fs::symlink_metadata(path).ok()?;
            Some((file.len(), file.modified().ok()?))
        })
    }
}

impl Settings {
    /// Second copies of settings in a shared folder, ordered by path.
    ///
    /// Services name them after the original, such as
    /// `bank (conflicted copy).json` or `bank 2.json`. A name this library could
    /// write itself counts as another setting.
    ///
    /// # Errors
    /// Returns [`Error::Unavailable`] when the shared folder can't be reached,
    /// and the errors of reading it.
    pub fn conflicts(&self) -> Result<Vec<Conflict>> {
        let Some(shared) = self.reachable()? else {
            return Ok(Vec::new());
        };
        let settings = shared.all()?;
        let mut conflicts = Vec::new();
        shared.walk(|file, path| {
            if name::path(file).is_err()
                && matches!(file_exists(path), Ok(true))
                && let Some(original) = original(file, &settings)
            {
                let mut conflict = Conflict {
                    name: original.to_owned(),
                    copy: path.to_path_buf(),
                    seen: [None, None],
                };
                conflict.seen = conflict.stamps();
                conflicts.push(conflict);
            }
            Ok(())
        })?;
        conflicts.sort_by(|one, other| one.copy.cmp(&other.copy));
        Ok(conflicts)
    }

    /// End a conflict by keeping one side and deleting the other. If a setting
    /// has several second copies, list them again after settling one.
    ///
    /// # Errors
    /// Returns [`Error::Changed`] when either side changed or went away since it
    /// was listed, and the errors of [`Settings::write`].
    pub fn settle(&self, conflict: &Conflict, keep: Keep) -> Result<()> {
        let changed = || Error::Changed(conflict.copy.clone());
        self.change(&conflict.name, |folder| {
            let now = conflict.stamps();
            if now.contains(&None)
                || now != conflict.seen
                || !conflict.copy.starts_with(folder.path())
            {
                return Err(changed());
            }
            if keep == Keep::Copy {
                let contents = read_file(&conflict.copy)?.ok_or_else(changed)?;
                folder.write(&conflict.name, &contents)?;
            }
            remove_file(&conflict.copy).map(drop)
        })
    }
}

/// The setting that `file` is a copy of: the same name with something added
/// before the extension.
fn original<'a>(file: &str, settings: &'a [String]) -> Option<&'a str> {
    let (folder, file) = split(file);
    let file = file.to_lowercase();
    settings
        .iter()
        .filter(|setting| {
            let (place, setting) = split(setting);
            let (stem, extension) = setting
                .rfind('.')
                .map_or((setting, ""), |dot| setting.split_at(dot));
            place == folder
                && file
                    .strip_suffix(extension)
                    .and_then(|name| name.strip_prefix(stem))
                    .and_then(|added| added.chars().next())
                    .is_some_and(|first| !first.is_alphanumeric())
        })
        // `bank-2 (1).json` is a copy of `bank-2.json`, not of `bank.json`.
        .max_by_key(|setting| setting.len())
        .map(String::as_str)
}

fn split(name: &str) -> (&str, &str) {
    name.rsplit_once('/').unwrap_or(("", name))
}

#[cfg(test)]
mod tests {
    use super::original;

    #[test]
    fn copies_are_matched_to_the_setting_they_are_named_after() {
        let settings = ["logins/bank.json", "logins/bank-2.json", "theme"].map(str::to_owned);
        for (file, setting) in [
            (
                "logins/bank (Ada's conflicted copy 2027-01-02).json",
                "logins/bank.json",
            ),
            ("logins/bank 2.json", "logins/bank.json"),
            ("logins/bank (1).json", "logins/bank.json"),
            ("logins/bank-ADAS-MAC.json", "logins/bank.json"),
            (
                "logins/bank.sync-conflict-20270102-ABCDEF.json",
                "logins/bank.json",
            ),
            ("logins/bank-2 (1).json", "logins/bank-2.json"),
            ("theme (1)", "theme"),
        ] {
            assert_eq!(original(file, &settings), Some(setting), "{file}");
        }
        for file in [
            "logins/Notes.txt",
            "logins/Bank.json",
            "logins/Banker.json",
            "bank 2.json",
            "logins/.DS_Store",
        ] {
            assert_eq!(original(file, &settings), None, "{file}");
        }
    }
}
