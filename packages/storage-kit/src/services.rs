//! The folders that sync services keep on this computer.

use std::{
    collections::BTreeSet,
    ffi::OsString,
    fs,
    path::{Path, PathBuf},
};

/// A program that keeps a folder equal on several computers.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Service {
    ICloud,
    Dropbox,
    GoogleDrive,
    OneDrive,
}

impl Service {
    /// The name people know it by.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::ICloud => "iCloud Drive",
            Self::Dropbox => "Dropbox",
            Self::GoogleDrive => "Google Drive",
            Self::OneDrive => "OneDrive",
        }
    }
}

/// A folder that a service syncs. One service can have several, such as one
/// for each account.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Synced {
    pub service: Service,
    pub folder: PathBuf,
}

/// The synced folders on this computer, found where each service puts them by
/// default. A folder the user moved isn't found.
///
/// This looks for the folders without opening them. A folder can remain after
/// its service was turned off.
#[must_use]
pub fn synced() -> Vec<Synced> {
    std::env::home_dir().map_or_else(Vec::new, |home| find(&home, |name| std::env::var_os(name)))
}

fn find(home: &Path, variable: impl Fn(&str) -> Option<OsString>) -> Vec<Synced> {
    let mut places = vec![
        (
            Service::ICloud,
            home.join("Library/Mobile Documents/com~apple~CloudDocs"),
        ),
        (Service::ICloud, home.join("iCloudDrive")),
        (Service::Dropbox, home.join("Dropbox")),
        (Service::GoogleDrive, home.join("Google Drive/My Drive")),
        (Service::GoogleDrive, PathBuf::from(r"G:\My Drive")),
        (Service::OneDrive, home.join("OneDrive")),
    ];
    places.extend(
        ["OneDrive", "OneDriveConsumer", "OneDriveCommercial"]
            .into_iter()
            .filter_map(&variable)
            .map(|folder| (Service::OneDrive, PathBuf::from(folder))),
    );
    // macOS gives each account of a service its own folder here.
    for entry in fs::read_dir(home.join("Library/CloudStorage"))
        .into_iter()
        .flatten()
        .flatten()
    {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if name.starts_with("Dropbox") {
            places.push((Service::Dropbox, entry.path()));
        } else if name.starts_with("OneDrive") {
            places.push((Service::OneDrive, entry.path()));
        } else if name.starts_with("GoogleDrive") {
            places.push((Service::GoogleDrive, entry.path().join("My Drive")));
        }
    }
    places.retain(|(_, folder)| folder.is_absolute() && folder.is_dir());
    places.sort();
    // A service can leave a link where its folder used to be.
    let mut known = BTreeSet::new();
    places.retain(|(_, folder)| {
        known.insert(fs::canonicalize(folder).unwrap_or_else(|_| folder.clone()))
    });
    places
        .into_iter()
        .map(|(service, folder)| Synced { service, folder })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::{Service, find};
    use std::fs;

    #[test]
    fn only_folders_that_exist_are_found_and_each_account_has_its_own() {
        let home = tempfile::tempdir().unwrap();
        let home = home.path();
        assert!(find(home, |_| None).is_empty());

        let work = home.join("OneDrive - Acme");
        for folder in [
            "Library/Mobile Documents/com~apple~CloudDocs",
            "Library/CloudStorage/GoogleDrive-ada@example.com/My Drive",
            "Library/CloudStorage/GoogleDrive-acme@example.com/My Drive",
            "Library/CloudStorage/Acme-ada",
            "OneDrive - Acme",
        ] {
            fs::create_dir_all(home.join(folder)).unwrap();
        }
        let found = find(home, |name| {
            (name == "OneDriveCommercial" || name == "OneDrive").then(|| work.clone().into())
        });
        let services: Vec<_> = found.iter().map(|synced| synced.service).collect();
        assert_eq!(
            services,
            [
                Service::ICloud,
                Service::GoogleDrive,
                Service::GoogleDrive,
                Service::OneDrive,
            ]
        );
        assert_eq!(found[3].folder, work);
    }

    #[cfg(unix)]
    #[test]
    fn a_link_to_a_folder_is_not_a_second_folder() {
        let home = tempfile::tempdir().unwrap();
        let home = home.path();
        let folder = home.join("Library/CloudStorage/Dropbox");
        fs::create_dir_all(&folder).unwrap();
        std::os::unix::fs::symlink(&folder, home.join("Dropbox")).unwrap();
        assert_eq!(find(home, |_| None).len(), 1);
    }
}
