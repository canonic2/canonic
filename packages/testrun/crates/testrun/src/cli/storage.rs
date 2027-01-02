//! Where this user's settings are, through Storage Kit's shared command.
use super::presentation;
use crate::error::{Error, Result};
use crate::logins::APP;
use canonic_storage_kit::{
    Location, Storage,
    command::{self, App, Command},
};

/// Names the settings folder inside a synced one. Other computers look for the
/// same name: keep it.
const FOLDER: &str = "Canonic/testrun";

pub(super) fn run(command: Command, machine: bool) -> Result<()> {
    let app = App {
        name: APP.name,
        folder: FOLDER,
    };
    let terminal = !machine && super::setup::interactive();
    let reply = Storage::for_user(APP.name)
        .map_err(command::Error::from)
        .and_then(|storage| command::run(command, storage.settings(), app, terminal))
        .map_err(|error| Error::new(&error.code().to_ascii_uppercase(), error.to_string()))?;
    let data = serde_json::to_value(&reply).expect("Storage replies serialize");
    if machine {
        presentation::print_result(data, true, "Settings")
    } else {
        presentation::text(&reply.text(), &data)
    }
}

/// Says that settings come from this computer's last copy, if they do.
pub(super) fn offline_note() -> Option<String> {
    let storage = Storage::for_user(APP.name).ok()?;
    let Ok(Location::Offline(folder)) = storage.settings().location() else {
        return None;
    };
    Some(format!(
        "{} can't be reached, so this is the last copy on this computer.",
        folder.display()
    ))
}

#[cfg(test)]
mod tests {
    use crate::cli::CommandLine;
    use clap::Parser;

    #[test]
    fn storage_commands_parse_and_take_one_place() {
        for args in [
            &["show"][..],
            &["move"],
            &["move", "--to", "icloud", "--yes", "--json"],
            &["move", "--to", "computer", "--last-copy"],
            &["move", "--folder", "/dotfiles", "--keep", "chosen"],
            &["conflicts", "--keep", "setting"],
            &["conflicts", "/notes/bank 2.json", "--keep", "copy"],
        ] {
            let args = ["testrun", "storage"].iter().chain(args);
            assert!(CommandLine::try_parse_from(args).is_ok());
        }
        let both = [
            "testrun", "storage", "move", "--to", "icloud", "--folder", "/x",
        ];
        assert!(CommandLine::try_parse_from(both).is_err());
    }
}
