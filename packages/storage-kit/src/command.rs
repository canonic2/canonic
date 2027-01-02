//! The `storage` command, which lets a person choose where an application
//! keeps its settings.
//!
//! An application adds [`Command`] to its own command line and passes it to
//! [`run`]. Every application then offers the same command.

mod ask;
mod moving;
mod reply;
#[cfg(test)]
mod tests;

pub use reply::{Reply, SecondCopy, Status};

use crate::{Conflict, Keep, Prefer, Settings, Synced, synced};
use ask::{Ask, Terminal};
use canonic_tui_kit::picker::Choice;
use std::{
    fs,
    path::{Path, PathBuf},
    time::SystemTime,
};

/// The application whose settings these are.
#[derive(Clone, Copy, Debug)]
pub struct App {
    /// The command a person types, such as `acme`.
    pub name: &'static str,
    /// The folder for its settings inside the one a person chooses, such as
    /// `Acme/reports`. Keep it the same between releases and different for each
    /// application.
    pub folder: &'static str,
}

/// Choose where settings are kept.
#[derive(Debug, clap::Subcommand)]
pub enum Command {
    /// Show where settings are and whether they can be reached.
    Show,
    /// Keep settings in a synced folder, or bring them back to this computer.
    Move(Move),
    /// Choose between a setting and the second copy a sync service made of it.
    Conflicts {
        /// Second copy to settle, as this command lists it. All of them when
        /// left out.
        file: Option<PathBuf>,
        /// Keep this side and delete the other, without asking.
        #[arg(long, value_enum)]
        keep: Option<Keep>,
    },
}

/// Where to move settings, and the answers to give in a script.
#[derive(Debug, Default, clap::Args)]
pub struct Move {
    /// Service whose folder to use, or `computer` to stop sharing.
    #[arg(long, value_enum, conflicts_with = "folder")]
    pub to: Option<Target>,
    /// Another folder to use, such as a Git repository.
    #[arg(long, value_name = "FOLDER")]
    pub folder: Option<PathBuf>,
    /// Version to keep of settings that differ in the two places.
    #[arg(long, value_enum)]
    pub keep: Option<Prefer>,
    /// Continue with this computer's last copy if the folder in use can't be
    /// reached.
    #[arg(long)]
    pub last_copy: bool,
    /// Move without asking.
    #[arg(long)]
    pub yes: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, clap::ValueEnum)]
pub enum Target {
    Icloud,
    Dropbox,
    GoogleDrive,
    Onedrive,
    /// This computer only.
    Computer,
}

/// Why the command stopped.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("choose a place with `--to` or `--folder`, or run this in a terminal")]
    NeedsPlace,
    #[error("moving settings needs a terminal or `--yes`")]
    NeedsConfirmation,
    #[error(
        "some settings in {} can't be reached; add `--last-copy` to continue with this computer's \
         last copy",
        .0.display()
    )]
    NeedsLastCopy(PathBuf),
    #[error(
        "these settings differ in the two places: {}; choose with `--keep current` or \
         `--keep chosen`",
        .0.join(", ")
    )]
    NeedsVersion(Vec<String>),
    #[error("{0} has several second copies; name the one to keep before `--keep copy`")]
    SeveralCopies(String),
    #[error("{} is not a second copy of a setting", .0.display())]
    NoCopy(PathBuf),
    #[error("there is no {0} folder on this computer; give its path with `--folder`")]
    NoService(&'static str),
    #[error("{0} has several folders on this computer; give the path of one with `--folder`")]
    SeveralAccounts(&'static str),
    #[error("{} is not a folder on this computer", .0.display())]
    NoFolder(PathBuf),
    #[error("cancelled; settings are where they were")]
    Cancelled,
    #[error("the terminal prompt failed: {0}")]
    Terminal(#[from] std::io::Error),
    #[error(transparent)]
    Storage(#[from] crate::Error),
}

impl Error {
    /// A stable name for this failure, for structured output.
    #[must_use]
    pub fn code(&self) -> &'static str {
        match self {
            Self::NeedsPlace
            | Self::NeedsConfirmation
            | Self::NeedsLastCopy(_)
            | Self::NeedsVersion(_)
            | Self::SeveralCopies(_) => "storage_needs_choice",
            Self::NoCopy(_) => "storage_copy_not_found",
            Self::NoService(_) | Self::SeveralAccounts(_) | Self::NoFolder(_) => {
                "storage_folder_not_found"
            }
            Self::Cancelled => "setup_cancelled",
            Self::Terminal(_) => "terminal_failed",
            Self::Storage(crate::Error::Unavailable(_)) => "storage_unavailable",
            Self::Storage(crate::Error::Busy(_)) => "storage_busy",
            Self::Storage(_) => "storage_failed",
        }
    }
}

/// Result of the command.
pub type Result<T> = std::result::Result<T, Error>;

/// Run one command. `terminal` says whether a person can answer questions on
/// this process's terminal.
///
/// # Errors
/// Returns an error that names the missing option when a question can't be
/// asked, [`Error::Cancelled`] when the person stops, and the failures of the
/// two folders.
pub fn run(command: Command, settings: &Settings, app: App, terminal: bool) -> Result<Reply> {
    let mut ask = Terminal;
    let ask = terminal.then_some(&mut ask as &mut dyn Ask);
    answer(command, settings, app, &synced(), ask)
}

fn answer(
    command: Command,
    settings: &Settings,
    app: App,
    places: &[Synced],
    ask: Option<&mut (dyn Ask + '_)>,
) -> Result<Reply> {
    let reply = match command {
        Command::Show => Reply::Status,
        Command::Move(options) => {
            moving::run(&options, settings, app, places, ask)?;
            Reply::Status
        }
        Command::Conflicts { file, keep } => {
            settle_conflicts(file.as_deref(), keep, settings, ask)?;
            Reply::Conflicts
        }
    };
    Ok(reply(Status::read(settings, app, places)?))
}

/// Settle conflicts as told. Without an answer they are only listed.
fn settle_conflicts(
    file: Option<&Path>,
    keep: Option<Keep>,
    settings: &Settings,
    mut ask: Option<&mut (dyn Ask + '_)>,
) -> Result<()> {
    let mut copies = settings.conflicts()?;
    if let Some(file) = file {
        copies.retain(|conflict| conflict.copy() == file);
        if copies.is_empty() {
            return Err(Error::NoCopy(file.to_path_buf()));
        }
    }
    // Each would replace the one before, and only the last would be left.
    if keep == Some(Keep::Copy)
        && let Some((_, again)) = copies.iter().enumerate().find(|(index, conflict)| {
            let earlier = &copies[..*index];
            earlier.iter().any(|other| other.name() == conflict.name())
        })
    {
        return Err(Error::SeveralCopies(again.name().to_owned()));
    }
    for listed in copies {
        // Settling one copy can change the setting of the next one.
        let now = settings.conflicts()?;
        let Some(conflict) = now.iter().find(|now| now.copy() == listed.copy()) else {
            continue;
        };
        let keep = match (keep, ask.as_deref_mut()) {
            (Some(keep), _) => Some(keep),
            (None, Some(ask)) => choose_side(ask, conflict)?,
            (None, None) => return Ok(()),
        };
        if let Some(keep) = keep {
            settings.settle(conflict, keep)?;
        }
    }
    Ok(())
}

/// Ask which side to keep, or `None` to decide later.
fn choose_side(ask: &mut dyn Ask, conflict: &Conflict) -> Result<Option<Keep>> {
    let setting = conflict.setting();
    let (setting_time, copy_time) = (changed(&setting), changed(conflict.copy()));
    let side = |id: &str, label: &str, path: &Path, newer: bool| {
        let mut choice = Choice::new(id, label);
        let newer = if newer { "newer, " } else { "" };
        choice.detail = format!("{newer}{}", path.display());
        choice
    };
    let chosen = ask.choose(
        &format!("Which version of {} do you want to keep?", conflict.name()),
        "The other one is deleted.",
        vec![
            Choice::new("later", "Decide later"),
            side(
                "setting",
                "The one in use",
                &setting,
                setting_time > copy_time,
            ),
            side(
                "copy",
                "The second copy",
                conflict.copy(),
                copy_time > setting_time,
            ),
        ],
    )?;
    Ok(match chosen.as_str() {
        "setting" => Some(Keep::Setting),
        "copy" => Some(Keep::Copy),
        _ => None,
    })
}

fn changed(path: &Path) -> Option<SystemTime> {
    fs::metadata(path).ok()?.modified().ok()
}
