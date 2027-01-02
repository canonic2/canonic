//! The command as a person and a script use it, with folders in place of a
//! sync service.

use super::{App, Ask, Command, Error, Move, Reply, Result, Status, Target, answer};
use crate::{Comparison, Keep, Location, Prefer, Service, Settings, Storage, Synced};
use canonic_tui_kit::picker::Choice;
use std::{collections::VecDeque, fs, path::Path};
use tempfile::TempDir;

const APP: App = App {
    name: "acme",
    folder: "Acme/reports",
};

/// A person who gives these answers in order, then cancels. A choice is
/// answered by its label, and a review by `yes`.
struct Person {
    answers: VecDeque<String>,
    shown: String,
}

impl Person {
    fn new(answers: &[&str]) -> Self {
        Self {
            answers: answers.iter().copied().map(str::to_owned).collect(),
            shown: String::new(),
        }
    }

    fn next(&mut self, question: &str) -> Result<String> {
        self.shown.push_str(question);
        self.shown.push('\n');
        self.answers.pop_front().ok_or(Error::Cancelled)
    }
}

impl Ask for Person {
    fn choose(&mut self, title: &str, context: &str, choices: Vec<Choice>) -> Result<String> {
        let labels: Vec<_> = choices.iter().map(|choice| choice.label.as_str()).collect();
        let answer = self.next(&format!("{title}\n{context}\n{}", labels.join("\n")))?;
        let chosen = choices.into_iter().find(|choice| choice.label == answer);
        Ok(chosen.unwrap_or_else(|| panic!("no choice {answer}")).id)
    }

    fn text(&mut self, title: &str) -> Result<String> {
        self.next(title)
    }

    fn confirm(&mut self, review: &str) -> Result<()> {
        if self.next(review)? == "yes" {
            Ok(())
        } else {
            Err(Error::Cancelled)
        }
    }
}

/// A computer with Dropbox, and the folder Dropbox keeps.
struct Computer {
    root: TempDir,
    storage: Storage,
    places: Vec<Synced>,
}

impl Computer {
    fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        let folder = root.path().join("Dropbox");
        fs::create_dir(&folder).unwrap();
        Self {
            storage: Storage::under(root.path().join("acme")),
            places: vec![Synced {
                service: Service::Dropbox,
                folder,
            }],
            root,
        }
    }

    fn settings(&self) -> &Settings {
        self.storage.settings()
    }

    fn dropbox(&self) -> &Path {
        &self.places[0].folder
    }

    fn run(&self, command: Command) -> Result<Reply> {
        answer(command, self.settings(), APP, &self.places, None)
    }

    fn ask(&self, command: Command, person: &mut Person) -> Result<Reply> {
        answer(command, self.settings(), APP, &self.places, Some(person))
    }

    fn move_to(&self, options: Move) -> Result<Status> {
        self.run(Command::Move(options)).map(|reply| match reply {
            Reply::Status(status) => status,
            reply @ Reply::Conflicts(_) => panic!("{reply:?}"),
        })
    }
}

fn to(target: Target) -> Move {
    Move {
        to: Some(target),
        yes: true,
        ..Move::default()
    }
}

#[test]
fn a_person_moves_settings_to_a_service_and_back() {
    let computer = Computer::new();
    let settings = computer.settings();
    settings.write("logins/bank.json", b"one").unwrap();

    let mut person = Person::new(&["Dropbox", "yes"]);
    let reply = computer
        .ask(Command::Move(Move::default()), &mut person)
        .unwrap();
    assert!(
        person.shown.contains("Settings to copy there: 1"),
        "{}",
        person.shown
    );
    assert!(person.shown.contains("Passwords"), "{}", person.shown);
    assert!(reply.text().contains("in Dropbox"), "{}", reply.text());
    let copy = computer.dropbox().join("Acme/reports/logins/bank.json");
    assert_eq!(fs::read(copy).unwrap(), b"one");

    settings.write("logins/bank.json", b"two").unwrap();
    let mut person = Person::new(&["This computer only", "yes"]);
    let reply = computer
        .ask(Command::Move(Move::default()), &mut person)
        .unwrap();
    assert!(
        reply.text().contains("on this computer"),
        "{}",
        reply.text()
    );
    assert_eq!(settings.read("logins/bank.json").unwrap().unwrap(), b"two");
}

#[test]
fn a_cancelled_move_changes_nothing() {
    let computer = Computer::new();
    computer.settings().write("theme.json", b"dark").unwrap();
    for answers in [&[][..], &["Dropbox"], &["Dropbox", "no"]] {
        let moved = computer.ask(Command::Move(Move::default()), &mut Person::new(answers));
        assert!(matches!(moved, Err(Error::Cancelled)), "{moved:?}");
    }
    assert_eq!(fs::read_dir(computer.dropbox()).unwrap().count(), 0);
}

#[test]
fn a_script_names_every_decision_that_a_person_would_be_asked_for() {
    let computer = Computer::new();
    computer.settings().write("theme.json", b"dark").unwrap();
    let attempt = |options| computer.move_to(options).unwrap_err();
    assert!(matches!(attempt(Move::default()), Error::NeedsPlace));
    let unconfirmed = Move {
        yes: false,
        ..to(Target::Dropbox)
    };
    assert!(matches!(attempt(unconfirmed), Error::NeedsConfirmation));
    assert!(matches!(
        attempt(to(Target::Icloud)),
        Error::NoService("iCloud Drive")
    ));

    let there = Storage::under(computer.root.path().join("other"));
    there.settings().write("theme.json", b"light").unwrap();
    let folder = computer.dropbox().join(APP.folder);
    there.settings().move_to(&folder, None).unwrap();
    assert!(matches!(
        attempt(to(Target::Dropbox)),
        Error::NeedsVersion(names) if names == ["theme.json"]
    ));
    let status = computer
        .move_to(Move {
            keep: Some(Prefer::Chosen),
            ..to(Target::Dropbox)
        })
        .unwrap();
    assert_eq!(status.service, Some("Dropbox"));
    let settings = computer.settings();
    assert_eq!(settings.read("theme.json").unwrap().unwrap(), b"light");
}

#[test]
fn another_folder_has_to_exist_and_gets_the_same_folder_inside() {
    let computer = Computer::new();
    let folder = computer.root.path().join("dotfiles");
    let options = || Move {
        folder: Some(folder.clone()),
        yes: true,
        ..Move::default()
    };
    assert!(matches!(
        computer.move_to(options()),
        Err(Error::NoFolder(missing)) if missing == folder
    ));
    assert!(!folder.exists());

    fs::create_dir(&folder).unwrap();
    let status = computer.move_to(options()).unwrap();
    assert_eq!(status.folder, folder.join("Acme/reports"));
    assert_eq!(status.service, None);
    // Naming the folder that is already in use changes nothing.
    let again = Move {
        folder: Some(status.folder.clone()),
        ..options()
    };
    assert_eq!(computer.move_to(again).unwrap(), status);
}

#[test]
fn leaving_an_unreachable_folder_is_a_decision() {
    let computer = Computer::new();
    let settings = computer.settings();
    settings.write("theme.json", b"dark").unwrap();
    computer.move_to(to(Target::Dropbox)).unwrap();
    fs::rename(computer.dropbox(), computer.root.path().join("gone")).unwrap();

    let reply = computer.run(Command::Show).unwrap();
    assert!(reply.text().contains("can't be reached"), "{reply:?}");
    let left = computer.move_to(to(Target::Computer));
    assert!(matches!(left, Err(Error::NeedsLastCopy(_))), "{left:?}");
    assert!(matches!(settings.location(), Ok(Location::Offline(_))));

    let mut person = Person::new(&["This computer only", "yes"]);
    computer
        .ask(Command::Move(Move::default()), &mut person)
        .unwrap();
    assert!(person.shown.contains("last copy"), "{}", person.shown);
    settings.write("theme.json", b"light").unwrap();
}

#[test]
fn a_person_chooses_between_a_setting_and_its_second_copy() {
    let computer = Computer::new();
    let settings = computer.settings();
    settings.write("bank.json", b"one").unwrap();
    computer.move_to(to(Target::Dropbox)).unwrap();
    let copy = computer
        .dropbox()
        .join("Acme/reports/bank (conflicted copy).json");
    fs::write(&copy, "two").unwrap();

    let ask = || Command::Conflicts {
        file: None,
        keep: None,
    };
    let reply = computer.run(ask()).unwrap();
    assert!(reply.text().contains("conflicted copy"), "{reply:?}");
    let mut person = Person::new(&["Decide later"]);
    computer.ask(ask(), &mut person).unwrap();
    assert!(copy.exists());

    let mut person = Person::new(&["The second copy"]);
    let reply = computer.ask(ask(), &mut person).unwrap();
    assert_eq!(reply.text(), "No setting has a second copy.");
    assert_eq!(settings.read("bank.json").unwrap().unwrap(), b"two");
    assert!(!copy.exists());

    fs::write(&copy, "three").unwrap();
    let settle = |file: Option<&Path>, keep| {
        computer.run(Command::Conflicts {
            file: file.map(Path::to_path_buf),
            keep: Some(keep),
        })
    };
    settle(None, Keep::Setting).unwrap();
    assert_eq!(settings.read("bank.json").unwrap().unwrap(), b"two");
    assert!(!copy.exists());

    // With several copies, a script has to name the one to keep.
    let other = copy.with_file_name("bank (1).json");
    fs::write(&copy, "three").unwrap();
    fs::write(&other, "four").unwrap();
    let refused = settle(None, Keep::Copy);
    assert!(
        matches!(&refused, Err(Error::SeveralCopies(name)) if name == "bank.json"),
        "{refused:?}"
    );
    assert!(copy.exists() && other.exists());
    let Ok(Reply::Conflicts(left)) = settle(Some(&copy), Keep::Copy) else {
        panic!("the named copy is kept")
    };
    assert_eq!((left.conflicts_total, &left.conflicts[0].copy), (1, &other));
    assert_eq!(settings.read("bank.json").unwrap().unwrap(), b"three");
    assert!(matches!(
        settle(Some(&copy), Keep::Copy),
        Err(Error::NoCopy(_))
    ));
}

#[test]
fn a_move_does_only_what_the_person_reviewed() {
    let computer = Computer::new();
    let settings = computer.settings();
    settings.write("theme.json", b"dark").unwrap();
    let folder = computer.dropbox().join(APP.folder);
    let reviewed = settings.compare(&folder).unwrap();
    fs::create_dir_all(&folder).unwrap();
    fs::write(folder.join("theme.json"), "light").unwrap();

    let moved = settings.join(&folder, Some(Prefer::Current), false, Some(&reviewed));
    assert!(matches!(moved, Err(crate::Error::Changed(_))), "{moved:?}");
    assert_eq!(fs::read(folder.join("theme.json")).unwrap(), b"light");
    assert_eq!(settings.location().unwrap(), Location::Local);
    assert_ne!(reviewed, Comparison::default());
}

#[cfg(unix)]
#[test]
fn a_setting_that_cannot_be_read_does_not_trap_the_others() {
    use std::os::unix::fs::PermissionsExt;

    let computer = Computer::new();
    let settings = computer.settings();
    settings.write("bank.json", b"one").unwrap();
    computer.move_to(to(Target::Dropbox)).unwrap();
    let file = computer.dropbox().join("Acme/reports/bank.json");
    fs::set_permissions(&file, fs::Permissions::from_mode(0o000)).unwrap();

    let left = computer.move_to(to(Target::Computer));
    assert!(matches!(left, Err(Error::NeedsLastCopy(_))), "{left:?}");
    let status = computer
        .move_to(Move {
            last_copy: true,
            ..to(Target::Computer)
        })
        .unwrap();
    assert!(!status.shared);
    assert_eq!(settings.read("bank.json").unwrap().unwrap(), b"one");
}
