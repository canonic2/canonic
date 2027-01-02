//! `storage move`: pick a place, review what changes, then move.

use super::{App, Error, Move, Result, Target, ask::Ask};
use crate::{Comparison, Location, Prefer, Service, Settings, Synced};
use canonic_tui_kit::picker::Choice;
use std::path::{Path, PathBuf};

pub(super) fn run(
    options: &Move,
    settings: &Settings,
    app: App,
    places: &[Synced],
    mut ask: Option<&mut (dyn Ask + '_)>,
) -> Result<()> {
    let now = settings.location()?;
    let chosen = match (options.to, &options.folder) {
        (Some(target), _) => synced(target, places)?,
        (None, Some(folder)) => Some(absolute(folder)?),
        (None, None) => {
            let ask = ask.as_deref_mut().ok_or(Error::NeedsPlace)?;
            choose(ask, app, &now, places)?
        }
    };
    // Checked because a move would create a folder that is missing.
    let check = || match &chosen {
        Some(folder) if !folder.is_dir() => Err(Error::NoFolder(folder.clone())),
        _ => Ok(()),
    };
    check()?;
    let folder = chosen.as_ref().map(|folder| {
        if folder.ends_with(app.folder) {
            folder.clone()
        } else {
            folder.join(app.folder)
        }
    });
    let unchanged = match (&now, &folder) {
        (Location::Local, None) => true,
        (Location::Shared(now), Some(folder)) => now == folder,
        _ => false,
    };
    if unchanged {
        return Ok(());
    }

    let found = folder
        .as_deref()
        .map(|folder| settings.compare(folder))
        .transpose()?
        .unwrap_or_default();
    // The review explains the last copy, so only a person who sees it can skip
    // the option.
    if let Location::Offline(folder) = &now
        && !options.last_copy
        && (options.yes || ask.is_none())
    {
        return Err(Error::NeedsLastCopy(folder.clone()));
    }
    let prefer = prefer(options, &found, ask.as_deref_mut())?;
    if !options.yes {
        let review = review(settings, app, &now, folder.as_deref(), &found, prefer);
        ask.ok_or(Error::NeedsConfirmation)?.confirm(&review)?;
        check()?;
    }

    let last_copy = options.last_copy || matches!(now, Location::Offline(_));
    let moved = match &folder {
        Some(folder) => settings.join(folder, prefer, last_copy, Some(&found)),
        None if last_copy => settings.use_last_copy(),
        None => settings.move_back(),
    };
    moved.map_err(|error| match (error, now) {
        // The folder is there, but one of its settings can't be read.
        (crate::Error::Unavailable(gone), Location::Shared(now)) if gone == now => {
            Error::NeedsLastCopy(gone)
        }
        (error, _) => error.into(),
    })
}

/// The synced folder for a target given as an option, or `None` for this
/// computer.
fn synced(target: Target, places: &[Synced]) -> Result<Option<PathBuf>> {
    let service = match target {
        Target::Computer => return Ok(None),
        Target::Icloud => Service::ICloud,
        Target::Dropbox => Service::Dropbox,
        Target::GoogleDrive => Service::GoogleDrive,
        Target::Onedrive => Service::OneDrive,
    };
    let mut folders = places.iter().filter(|place| place.service == service);
    match (folders.next(), folders.next()) {
        (Some(place), None) => Ok(Some(place.folder.clone())),
        (None, _) => Err(Error::NoService(service.label())),
        (Some(_), Some(_)) => Err(Error::SeveralAccounts(service.label())),
    }
}

/// Ask for a folder, or `None` for this computer.
fn choose(
    ask: &mut dyn Ask,
    app: App,
    now: &Location,
    places: &[Synced],
) -> Result<Option<PathBuf>> {
    let mut choices: Vec<_> = places
        .iter()
        .enumerate()
        .map(|(index, place)| {
            let mut choice = Choice::new(index.to_string(), place.service.label());
            choice.detail = place.folder.display().to_string();
            choice.current = matches!(
                now,
                Location::Shared(now) | Location::Offline(now) if now.starts_with(&place.folder)
            );
            choice
        })
        .collect();
    choices.push(Choice::new("folder", "Another folder"));
    let mut computer = Choice::new("computer", "This computer only");
    computer.current = *now == Location::Local;
    choices.push(computer);
    let chosen = ask.choose(
        &format!("Where do you want to keep the settings of {}?", app.name),
        "Passwords, approvals and history always stay on this computer.",
        choices,
    )?;
    match chosen.as_str() {
        "computer" => Ok(None),
        "folder" => typed_path(ask.text("Path of the folder")?.trim()).map(Some),
        index => index
            .parse()
            .ok()
            .and_then(|index: usize| places.get(index))
            .map(|place| Some(place.folder.clone()))
            .ok_or(Error::Cancelled),
    }
}

/// A path as people type it. The shell doesn't replace `~` in an answer.
fn typed_path(text: &str) -> Result<PathBuf> {
    let path = Path::new(text);
    match path.strip_prefix("~") {
        Ok(rest) => Ok(std::env::home_dir().ok_or(crate::Error::NoHome)?.join(rest)),
        Err(_) => absolute(path),
    }
}

fn absolute(path: &Path) -> Result<PathBuf> {
    std::path::absolute(path).map_err(|_| Error::NoFolder(path.to_path_buf()))
}

/// Which version to keep of settings that differ, if any do.
fn prefer(
    options: &Move,
    found: &Comparison,
    ask: Option<&mut (dyn Ask + '_)>,
) -> Result<Option<Prefer>> {
    if options.keep.is_some() {
        return Ok(options.keep);
    }
    if found.different.is_empty() {
        return Ok(None);
    }
    let Some(ask) = ask else {
        return Err(Error::NeedsVersion(found.different.clone()));
    };
    let chosen = ask.choose(
        "These settings are different in the two places. Which version do you want to keep?",
        &found.different.join("\n"),
        vec![
            Choice::new("current", "The ones in use now"),
            Choice::new("chosen", "The ones already in the chosen folder"),
        ],
    )?;
    Ok(Some(if chosen == "chosen" {
        Prefer::Chosen
    } else {
        Prefer::Current
    }))
}

fn review(
    settings: &Settings,
    app: App,
    now: &Location,
    folder: Option<&Path>,
    found: &Comparison,
    prefer: Option<Prefer>,
) -> String {
    let to = folder.unwrap_or(settings.path());
    let mut lines = vec![format!("Move the settings of {}", app.name)];
    match now {
        Location::Local => lines.push(format!("From {}", settings.path().display())),
        Location::Shared(folder) => lines.push(format!("From {}", folder.display())),
        Location::Offline(folder) => lines.push(format!(
            "{} can't be reached. This uses the last copy on this computer, which may be missing \
             later changes",
            folder.display()
        )),
    }
    lines.push(format!("To {}", to.display()));
    if folder.is_none() {
        lines.push("The shared folder keeps its files for your other computers".to_owned());
    }
    let mut count = |files: &[String], what: &str| {
        if !files.is_empty() {
            lines.push(format!("{what}: {}", files.len()));
        }
    };
    count(&found.copied, "Settings to copy there");
    count(
        &found.added,
        "Settings already there, to use on this computer too",
    );
    let replaced = match prefer {
        Some(Prefer::Current) => "Settings to replace there",
        _ => "Settings to replace on this computer",
    };
    count(&found.different, replaced);
    lines.push("Passwords, approvals and history stay on this computer".to_owned());
    lines.join("\n")
}
