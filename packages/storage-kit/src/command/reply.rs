//! What the command reports.

use super::{App, Result};
use crate::{Location, Settings, Synced};
use serde::{Serialize, Serializer};
use std::path::{Path, PathBuf};

/// The most second copies one reply lists. Settling some makes room for the
/// rest.
const MAX_COPIES: usize = 16;

/// The result of one command, for structured output or as [text](Self::text).
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(untagged)]
pub enum Reply {
    /// Where settings are.
    Status(Status),
    /// Where settings are, with the conflicts that are left.
    Conflicts(Status),
}

/// Where an application's settings are.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Status {
    /// Whether they are in a folder that was chosen with a move.
    pub shared: bool,
    /// The service that syncs the folder, such as `iCloud Drive`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub service: Option<&'static str>,
    #[serde(serialize_with = "path")]
    pub folder: PathBuf,
    /// Whether the folder can be reached. If not, the application uses this
    /// computer's last copy and can't change settings.
    pub available: bool,
    /// How many second copies sync services made of settings.
    pub conflicts_total: usize,
    /// The first of these, at most 16.
    pub conflicts: Vec<SecondCopy>,
    #[serde(skip)]
    app: &'static str,
}

/// A setting with a second copy.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct SecondCopy {
    /// The setting's name.
    pub setting: String,
    /// The path of the second copy.
    #[serde(serialize_with = "path")]
    pub copy: PathBuf,
}

/// A path as text, also when it isn't valid text.
fn path<S: Serializer>(path: &Path, serializer: S) -> std::result::Result<S::Ok, S::Error> {
    serializer.collect_str(&path.display())
}

impl Status {
    pub(super) fn read(settings: &Settings, app: App, places: &[Synced]) -> Result<Self> {
        let (shared, available, folder) = match settings.location()? {
            Location::Local => (false, true, settings.path().to_path_buf()),
            Location::Shared(folder) => (true, true, folder),
            Location::Offline(folder) => (true, false, folder),
        };
        let conflicts = if available {
            settings.conflicts()?
        } else {
            Vec::new()
        };
        Ok(Self {
            shared,
            service: places
                .iter()
                .find(|place| shared && folder.starts_with(&place.folder))
                .map(|place| place.service.label()),
            folder,
            available,
            conflicts_total: conflicts.len(),
            conflicts: conflicts
                .into_iter()
                .take(MAX_COPIES)
                .map(|conflict| SecondCopy {
                    setting: conflict.name().to_owned(),
                    copy: conflict.copy().to_path_buf(),
                })
                .collect(),
            app: app.name,
        })
    }

    fn place(&self) -> String {
        let folder = self.folder.display();
        match (self.shared, self.service) {
            (false, _) => format!("on this computer: {folder}"),
            (true, Some(service)) => format!("in {service}: {folder}"),
            (true, None) => format!("in a shared folder: {folder}"),
        }
    }
}

impl Reply {
    fn status(&self) -> &Status {
        match self {
            Self::Status(status) | Self::Conflicts(status) => status,
        }
    }

    /// The result in words.
    #[must_use]
    pub fn text(&self) -> String {
        let status = self.status();
        let mut lines = Vec::new();
        if let Self::Conflicts(_) = self {
            if status.conflicts.is_empty() {
                return "No setting has a second copy.".to_owned();
            }
            lines.extend(status.conflicts.iter().map(|conflict| {
                format!(
                    "{} has a second copy: {}",
                    conflict.setting,
                    conflict.copy.display()
                )
            }));
            let more = status.conflicts_total - status.conflicts.len();
            if more > 0 {
                lines.push(format!(
                    "There are {more} more. They are listed once these are settled."
                ));
            }
            lines.push(format!(
                "To choose, run `{0} storage conflicts` in a terminal, or `{0} storage conflicts \
                 FILE` with `--keep setting` or `--keep copy`.",
                status.app
            ));
            return lines.join("\n");
        }
        lines.push(format!("Settings are {}", status.place()));
        if !status.available {
            lines.push(format!(
                "This folder can't be reached. Until it can, {0} uses the last copy on this \
                 computer and can't change settings. To stop using the folder, run `{0} storage \
                 move`.",
                status.app
            ));
        }
        if !status.conflicts.is_empty() {
            lines.push(format!(
                "Settings with a second copy: {}. Run `{} storage conflicts` to choose.",
                status.conflicts_total, status.app
            ));
        }
        lines.join("\n")
    }
}
