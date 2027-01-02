//! Settings that move to a folder another program syncs.

use crate::names;
use canonic_storage_kit::{
    Comparison, Error, Keep, Location, PageLimit, Prefer, Settings, Storage,
};
use std::{fs, path::PathBuf, time::Duration};
use tempfile::TempDir;

/// Two computers and the folder that a service keeps equal on both.
struct Desk {
    root: TempDir,
    shared: PathBuf,
}

impl Desk {
    fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        let shared = root.path().join("Dropbox/acme");
        Self { root, shared }
    }

    fn computer(&self, name: &str) -> Storage {
        Storage::under(self.root.path().join(name))
    }

    /// Make the shared folder disappear, as when its drive is disconnected.
    fn disconnect(&self) {
        let dropbox = self.root.path().join("Dropbox");
        fs::rename(dropbox, self.root.path().join("disconnected")).unwrap();
    }

    fn reconnect(&self) {
        let dropbox = self.root.path().join("Dropbox");
        fs::rename(self.root.path().join("disconnected"), dropbox).unwrap();
    }
}

fn read(settings: &Settings, name: &str) -> Option<String> {
    let contents = settings.read(name).unwrap();
    contents.map(|contents| String::from_utf8(contents).unwrap())
}

#[test]
fn a_second_computer_joins_the_settings_that_are_already_there() {
    let desk = Desk::new();
    let (first, second) = (desk.computer("first"), desk.computer("second"));
    let (first, second) = (first.settings(), second.settings());
    first.write("logins/bank.json", b"bank").unwrap();
    second.write("logins/shop.json", b"shop").unwrap();
    assert_eq!(first.location().unwrap(), Location::Local);

    first.move_to(&desk.shared, None).unwrap();
    assert_eq!(
        second.compare(&desk.shared).unwrap(),
        Comparison {
            copied: vec!["logins/shop.json".into()],
            added: vec!["logins/bank.json".into()],
            different: vec![],
        }
    );
    second.move_to(&desk.shared, None).unwrap();
    for settings in [first, second] {
        assert_eq!(
            settings.location().unwrap(),
            Location::Shared(desk.shared.clone())
        );
        assert_eq!(names(settings, "logins"), ["bank.json", "shop.json"]);
    }

    first.write("logins/bank.json", b"new").unwrap();
    assert_eq!(read(second, "logins/bank.json").unwrap(), "new");
    assert!(second.remove("logins/bank.json").unwrap());
    assert_eq!(read(first, "logins/bank.json"), None);
}

#[test]
fn only_settings_leave_the_computer() {
    let desk = Desk::new();
    let storage = desk.computer("first");
    storage.settings().write("theme.json", b"dark").unwrap();
    storage.state().write("approvals.json", b"bank").unwrap();
    storage.data().write("history.db", b"history").unwrap();
    storage.settings().move_to(&desk.shared, None).unwrap();
    let _lock = storage.lock("settings", Duration::ZERO).unwrap();

    let mut shared: Vec<_> = fs::read_dir(&desk.shared)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    shared.sort();
    assert_eq!(shared, [".storage", "theme.json"]);
}

#[test]
fn settings_that_differ_need_a_decision_before_anything_moves() {
    for (prefer, kept) in [(Prefer::Current, "mine"), (Prefer::Chosen, "theirs")] {
        let desk = Desk::new();
        let (first, second) = (desk.computer("first"), desk.computer("second"));
        let (first, second) = (first.settings(), second.settings());
        first.write("theme.json", b"theirs").unwrap();
        first.move_to(&desk.shared, None).unwrap();
        second.write("theme.json", b"mine").unwrap();
        second.write("bank.json", b"bank").unwrap();

        assert!(matches!(
            second.move_to(&desk.shared, None),
            Err(Error::Different(names)) if names == ["theme.json"]
        ));
        assert_eq!(second.location().unwrap(), Location::Local);
        assert_eq!(read(first, "bank.json"), None);

        second.move_to(&desk.shared, Some(prefer)).unwrap();
        assert_eq!(read(second, "theme.json").unwrap(), kept);
        assert_eq!(read(first, "theme.json").unwrap(), kept);
        assert_eq!(read(first, "bank.json").unwrap(), "bank");
    }
}

#[test]
fn a_folder_that_cannot_be_reached_leaves_the_last_copy_read_only() {
    let desk = Desk::new();
    let (first, second) = (desk.computer("first"), desk.computer("second"));
    let (first, second) = (first.settings(), second.settings());
    first.write("bank.json", b"one").unwrap();
    first.move_to(&desk.shared, None).unwrap();
    second.move_to(&desk.shared, None).unwrap();
    second.write("bank.json", b"two").unwrap();
    second.write("shop.json", b"unseen").unwrap();
    // Reading keeps the change that the other computer made.
    assert_eq!(read(first, "bank.json").unwrap(), "two");

    desk.disconnect();
    assert_eq!(
        first.location().unwrap(),
        Location::Offline(desk.shared.clone())
    );
    assert_eq!(read(first, "bank.json").unwrap(), "two");
    assert_eq!(names(first, ""), ["bank.json"]);
    // This computer never saw the file, which doesn't show that there is none.
    for result in [
        first.read("shop.json").map(drop),
        first.write("bank.json", b"three"),
        first.replace("bank.json", b"three", Some(b"two")),
        first.remove("bank.json").map(drop),
        first.move_back(),
    ] {
        assert!(
            matches!(&result, Err(Error::Unavailable(folder)) if *folder == desk.shared),
            "{result:?}"
        );
    }
    assert!(!desk.shared.exists());

    desk.reconnect();
    assert_eq!(read(first, "shop.json").unwrap(), "unseen");
    first.write("bank.json", b"three").unwrap();
    assert_eq!(read(second, "bank.json").unwrap(), "three");
}

#[test]
fn a_setting_that_is_missing_was_not_removed_unless_someone_did() {
    let desk = Desk::new();
    let (first, second) = (desk.computer("first"), desk.computer("second"));
    let (first, second) = (first.settings(), second.settings());
    for name in ["logins/bank.json", "logins/shop.json"] {
        first.write(name, b"one").unwrap();
    }
    first.move_to(&desk.shared, None).unwrap();
    second.move_to(&desk.shared, None).unwrap();

    // A service that starts over downloads one file after another.
    fs::remove_file(desk.shared.join("logins/bank.json")).unwrap();
    assert!(second.remove("logins/shop.json").unwrap());
    assert_eq!(read(first, "logins/bank.json").unwrap(), "one");
    assert_eq!(names(first, "logins"), ["bank.json"]);
    assert_eq!(read(first, "logins/shop.json"), None);
    assert!(matches!(
        first.replace("logins/bank.json", b"two", Some(b"one")),
        Err(Error::Changed(_))
    ));
    // The other computer may have changed the missing file.
    assert!(matches!(first.move_back(), Err(Error::Unavailable(_))));
    first.use_last_copy().unwrap();
    assert_eq!(names(first, "logins"), ["bank.json"]);

    // A removed setting can be saved again, and then be missing again.
    second.write("logins/shop.json", b"two").unwrap();
    fs::remove_file(desk.shared.join("logins/shop.json")).unwrap();
    assert_eq!(read(second, "logins/shop.json").unwrap(), "two");
}

#[test]
fn a_removed_setting_stays_removed_and_leaves_its_name_free() {
    let desk = Desk::new();
    let (first, second) = (desk.computer("first"), desk.computer("second"));
    let (first, second) = (first.settings(), second.settings());
    first.write("bank.json", b"one").unwrap();
    first.write("logins", b"one").unwrap();
    first.move_to(&desk.shared, None).unwrap();
    second.move_to(&desk.shared, None).unwrap();
    assert!(second.remove("bank.json").unwrap());

    // The record arrives before the file that shows where settings are.
    fs::remove_file(desk.shared.join(".storage")).unwrap();
    first.move_last_copy_to(&desk.shared, None).unwrap();
    assert_eq!(read(first, "bank.json"), None);
    assert_eq!(read(second, "bank.json"), None);

    assert!(first.remove("logins").unwrap());
    first.write("logins/bank.json", b"two").unwrap();
    assert_eq!(read(first, "logins/bank.json").unwrap(), "two");
    assert!(first.remove("logins/bank.json").unwrap());
    assert_eq!(read(first, "logins/bank.json"), None);
}

#[test]
fn an_empty_folder_in_place_of_the_shared_one_is_not_a_first_use() {
    let desk = Desk::new();
    let storage = desk.computer("first");
    let settings = storage.settings();
    settings.write("bank.json", b"one").unwrap();
    settings.move_to(&desk.shared, None).unwrap();
    desk.disconnect();
    fs::create_dir_all(&desk.shared).unwrap();
    assert_eq!(read(settings, "bank.json").unwrap(), "one");
    assert!(matches!(
        settings.write("bank.json", b"two"),
        Err(Error::Unavailable(_))
    ));
    assert_eq!(fs::read_dir(&desk.shared).unwrap().count(), 0);

    settings.use_last_copy().unwrap();
    settings.write("bank.json", b"two").unwrap();
    assert_eq!(settings.location().unwrap(), Location::Local);
    assert_eq!(read(settings, "bank.json").unwrap(), "two");
}

#[test]
fn moving_back_brings_every_change_and_leaves_the_shared_folder() {
    let desk = Desk::new();
    let (first, second) = (desk.computer("first"), desk.computer("second"));
    let (first, second) = (first.settings(), second.settings());
    first.write("bank.json", b"one").unwrap();
    first.write("old.json", b"").unwrap();
    first.move_to(&desk.shared, None).unwrap();
    second.move_to(&desk.shared, None).unwrap();
    second.write("logins/shop.json", b"shop").unwrap();
    second.remove("old.json").unwrap();

    first.move_back().unwrap();
    assert_eq!(first.location().unwrap(), Location::Local);
    assert_eq!(names(first, ""), ["bank.json"]);
    assert_eq!(read(first, "logins/shop.json").unwrap(), "shop");
    first.write("bank.json", b"two").unwrap();
    assert_eq!(read(second, "bank.json").unwrap(), "one");
    // Moving back twice changes nothing.
    first.move_back().unwrap();
    assert_eq!(read(first, "bank.json").unwrap(), "two");
}

#[test]
fn settings_move_from_one_shared_folder_to_another() {
    let desk = Desk::new();
    let storage = desk.computer("first");
    let settings = storage.settings();
    settings.write("bank.json", b"one").unwrap();
    settings.move_to(&desk.shared, None).unwrap();
    let other = desk.root.path().join("drive/acme");
    settings.move_to(&other, None).unwrap();
    settings.write("bank.json", b"two").unwrap();
    assert_eq!(fs::read(other.join("bank.json")).unwrap(), b"two");
    assert_eq!(fs::read(desk.shared.join("bank.json")).unwrap(), b"one");
}

#[test]
fn a_failed_move_of_the_last_copy_keeps_the_earlier_folder() {
    let desk = Desk::new();
    let (first, second) = (desk.computer("first"), desk.computer("second"));
    let (first, second) = (first.settings(), second.settings());
    first.write("theme.json", b"mine").unwrap();
    first.move_to(&desk.shared, None).unwrap();
    let other = desk.root.path().join("drive/acme");
    second.write("theme.json", b"theirs").unwrap();
    second.move_to(&other, None).unwrap();
    desk.disconnect();

    let offline = Location::Offline(desk.shared.clone());
    assert!(matches!(
        first.move_to(&other, None),
        Err(Error::Unavailable(_))
    ));
    assert!(matches!(
        first.move_last_copy_to(&other, None),
        Err(Error::Different(_))
    ));
    assert_eq!(first.location().unwrap(), offline);

    // The same folder can be set up again when it came back empty.
    first.move_last_copy_to(&desk.shared, None).unwrap();
    assert_eq!(
        first.location().unwrap(),
        Location::Shared(desk.shared.clone())
    );
    assert_eq!(read(first, "theme.json").unwrap(), "mine");

    first
        .move_last_copy_to(&other, Some(Prefer::Current))
        .unwrap();
    assert_eq!(read(second, "theme.json").unwrap(), "mine");
}

#[test]
fn a_folder_that_holds_the_application_or_is_relative_is_refused() {
    let desk = Desk::new();
    let storage = desk.computer("first");
    let settings = storage.settings();
    settings.write("bank.json", b"one").unwrap();
    for folder in [
        PathBuf::from("acme"),
        settings.path().join("more"),
        desk.root.path().to_path_buf(),
        storage.state().path().to_path_buf(),
        // Other spellings of the same folders.
        settings.path().with_file_name("SETTINGS"),
        settings.path().join("../state/shared"),
        desk.root.path().join("missing/../first"),
    ] {
        assert!(
            matches!(settings.move_to(&folder, None), Err(Error::InvalidFolder(refused)) if refused == folder),
            "{}",
            folder.display()
        );
    }
    #[cfg(unix)]
    {
        let link = desk.root.path().join("link");
        std::os::unix::fs::symlink(desk.root.path().join("first"), &link).unwrap();
        assert!(matches!(
            settings.move_to(&link.join("settings/shared"), None),
            Err(Error::InvalidFolder(_))
        ));
    }
}

#[test]
fn a_damaged_location_is_not_a_first_use() {
    let desk = Desk::new();
    let storage = desk.computer("first");
    let settings = storage.settings();
    settings.write("bank.json", b"one").unwrap();
    settings.move_to(&desk.shared, None).unwrap();
    let location = storage.state().path().join(".settings-location");
    fs::write(&location, "acme").unwrap();
    assert!(matches!(
        settings.read("bank.json"),
        Err(Error::Damaged(path)) if path == location
    ));
    assert!(settings.write("bank.json", b"two").is_err());
}

#[test]
fn second_copies_are_found_and_one_side_is_kept() {
    let desk = Desk::new();
    let storage = desk.computer("first");
    let settings = storage.settings();
    settings.write("logins/bank.json", b"one").unwrap();
    assert!(settings.conflicts().unwrap().is_empty());
    settings.move_to(&desk.shared, None).unwrap();
    let copy = desk.shared.join("logins/bank (conflicted copy).json");
    for (keep, kept) in [(Keep::Setting, "one"), (Keep::Copy, "two")] {
        fs::write(&copy, "two").unwrap();
        fs::write(desk.shared.join("logins/Notes.txt"), "").unwrap();
        let conflicts = settings.conflicts().unwrap();
        let [conflict] = conflicts.as_slice() else {
            panic!("{conflicts:?}")
        };
        assert_eq!(conflict.name(), "logins/bank.json");
        assert_eq!(conflict.copy(), copy);
        settings.settle(conflict, keep).unwrap();
        assert!(!copy.exists());
        assert_eq!(read(settings, "logins/bank.json").unwrap(), kept);
        assert!(matches!(
            settings.settle(conflict, Keep::Copy),
            Err(Error::Changed(_))
        ));
    }
    let page = settings.list("logins", None, PageLimit::default()).unwrap();
    assert_eq!(page.names, ["bank.json"]);

    // A person decides about the versions they saw.
    fs::write(&copy, "two").unwrap();
    let conflicts = settings.conflicts().unwrap();
    settings
        .write("logins/bank.json", b"a later change")
        .unwrap();
    for keep in [Keep::Setting, Keep::Copy] {
        assert!(matches!(
            settings.settle(&conflicts[0], keep),
            Err(Error::Changed(_))
        ));
    }
    assert!(copy.exists());
}
