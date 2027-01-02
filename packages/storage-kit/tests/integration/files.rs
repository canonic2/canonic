//! Reading, writing, replacing and listing files.

use crate::{names, storage};
use canonic_storage_kit::{Error, MAX_FILE_BYTES, PageLimit};
use std::fs;

#[test]
fn a_file_is_written_replaced_listed_and_removed() {
    let (_root, storage) = storage();
    let settings = storage.settings();
    settings.write("credentials/bank.json", b"one").unwrap();
    settings.write("credentials/bank.json", b"two").unwrap();
    settings.write("credentials/acme.json", b"").unwrap();
    settings.write("options.json", b"{}").unwrap();
    assert_eq!(
        settings.read("credentials/bank.json").unwrap().unwrap(),
        b"two"
    );
    assert_eq!(names(settings, ""), ["options.json"]);
    assert_eq!(names(settings, "credentials"), ["acme.json", "bank.json"]);

    assert!(settings.remove("credentials/bank.json").unwrap());
    assert!(!settings.remove("credentials/bank.json").unwrap());
    assert_eq!(settings.read("credentials/bank.json").unwrap(), None);

    // No staging file is left behind.
    let folder = settings.path().join("credentials");
    assert_eq!(fs::read_dir(folder).unwrap().count(), 1);
}

#[test]
fn a_replacement_is_refused_when_the_file_changed_since_it_was_read() {
    let (_root, storage) = storage();
    let settings = storage.settings();
    settings.replace("bank.json", b"one", None).unwrap();
    assert!(matches!(
        settings.replace("bank.json", b"two", None),
        Err(Error::Changed(_))
    ));
    settings.replace("bank.json", b"two", Some(b"one")).unwrap();
    assert!(matches!(
        settings.replace("bank.json", b"three", Some(b"one")),
        Err(Error::Changed(_))
    ));
    assert_eq!(settings.read("bank.json").unwrap().unwrap(), b"two");
    assert_eq!(fs::read_dir(settings.path()).unwrap().count(), 1);

    settings.remove("bank.json").unwrap();
    assert!(matches!(
        settings.replace("bank.json", b"three", Some(b"two")),
        Err(Error::Changed(_))
    ));
    assert_eq!(settings.read("bank.json").unwrap(), None);
}

#[test]
fn files_the_library_would_not_write_are_left_out_of_a_list() {
    let (_root, storage) = storage();
    let settings = storage.settings();
    settings.write("bank.json", b"").unwrap();
    fs::write(settings.path().join(".DS_Store"), "").unwrap();
    fs::write(settings.path().join("bank (conflicted copy).json"), "").unwrap();
    assert_eq!(names(settings, ""), ["bank.json"]);
}

#[test]
fn names_outside_the_folder_are_refused_before_anything_is_touched() {
    let (root, storage) = storage();
    let settings = storage.settings();
    for name in ["../bank.json", "/bank.json", "Bank.json", ""] {
        assert!(matches!(settings.read(name), Err(Error::InvalidName(_))));
        assert!(matches!(
            settings.write(name, b""),
            Err(Error::InvalidName(_))
        ));
        assert!(matches!(settings.remove(name), Err(Error::InvalidName(_))));
    }
    assert!(matches!(
        settings.list("..", None, PageLimit::default()),
        Err(Error::InvalidName(_))
    ));
    assert_eq!(fs::read_dir(root.path()).unwrap().count(), 0);
}

#[test]
fn a_folder_and_a_file_are_not_mistaken_for_each_other() {
    let (_root, storage) = storage();
    let settings = storage.settings();
    settings.write("credentials/bank.json", b"").unwrap();
    assert!(matches!(
        settings.read("credentials"),
        Err(Error::NotFile(_))
    ));
    assert!(matches!(
        settings.write("credentials", b""),
        Err(Error::NotFile(_))
    ));
    assert!(matches!(
        settings.write("credentials/bank.json/more", b""),
        Err(Error::NotFolder(_))
    ));
}

#[test]
fn a_file_in_place_of_a_folder_above_is_not_an_empty_folder() {
    let (root, storage) = storage();
    fs::write(root.path().join("acme"), "").unwrap();
    assert!(matches!(
        storage.settings().read("bank.json"),
        Err(Error::NotFolder(path)) if path == root.path().join("acme")
    ));
}

#[cfg(windows)]
#[test]
fn a_write_waits_for_a_program_that_has_the_file_open() {
    use std::{os::windows::fs::OpenOptionsExt, thread, time::Duration};
    const FILE_SHARE_READ: u32 = 1;
    let (_root, storage) = storage();
    let settings = storage.settings();
    settings.write("bank.json", b"one").unwrap();
    let held = fs::OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ)
        .open(settings.path().join("bank.json"))
        .unwrap();
    assert!(matches!(
        settings.write("bank.json", b"two"),
        Err(Error::Io { .. })
    ));
    assert_eq!(settings.read("bank.json").unwrap().unwrap(), b"one");
    assert_eq!(names(settings, ""), ["bank.json"]);

    thread::scope(|scope| {
        let writer = scope.spawn(|| settings.write("bank.json", b"two"));
        thread::sleep(Duration::from_millis(50));
        drop(held);
        writer.join().unwrap().unwrap();
    });
    assert_eq!(settings.read("bank.json").unwrap().unwrap(), b"two");
}

#[test]
fn files_over_the_limit_are_neither_written_nor_read() {
    let (_root, storage) = storage();
    let data = storage.data();
    let limit = usize::try_from(MAX_FILE_BYTES).unwrap();
    assert!(matches!(
        data.write("big", &vec![0; limit + 1]),
        Err(Error::TooLarge(_))
    ));
    let path = data.prepare().unwrap().join("big");
    let file = fs::File::create(path).unwrap();
    file.set_len(MAX_FILE_BYTES + 1).unwrap();
    assert!(matches!(data.read("big"), Err(Error::TooLarge(_))));
    file.set_len(MAX_FILE_BYTES).unwrap();
    assert_eq!(data.read("big").unwrap().unwrap().len(), limit);
}

#[cfg(unix)]
mod unix {
    use crate::{names, storage};
    use canonic_storage_kit::{Error, PageLimit};
    use std::{
        fs,
        os::unix::fs::{PermissionsExt, symlink},
        path::Path,
    };

    fn mode(path: &Path) -> u32 {
        fs::metadata(path).unwrap().permissions().mode() & 0o777
    }

    #[test]
    fn new_folders_and_files_are_private_to_the_user() {
        let (root, storage) = storage();
        let settings = storage.settings();
        settings.write("credentials/bank.json", b"").unwrap();
        let file = settings.path().join("credentials/bank.json");
        for folder in file
            .ancestors()
            .skip(1)
            .take_while(|folder| *folder != root.path())
        {
            assert_eq!(mode(folder), 0o700, "{}", folder.display());
        }
        assert_eq!(mode(&file), 0o600);

        fs::set_permissions(&file, fs::Permissions::from_mode(0o644)).unwrap();
        settings.write("credentials/bank.json", b"new").unwrap();
        assert_eq!(mode(&file), 0o600);
    }

    #[test]
    fn the_folder_can_be_a_link_to_another_place() {
        let (root, storage) = storage();
        let settings = storage.settings();
        let elsewhere = root.path().join("dropbox");
        fs::create_dir(&elsewhere).unwrap();
        fs::create_dir_all(settings.path().parent().unwrap()).unwrap();
        symlink(&elsewhere, settings.path()).unwrap();
        settings.write("bank.json", b"one").unwrap();
        assert_eq!(fs::read(elsewhere.join("bank.json")).unwrap(), b"one");
        assert_eq!(names(settings, ""), ["bank.json"]);

        // A disconnected drive is an error, not an empty folder.
        fs::rename(&elsewhere, root.path().join("disconnected")).unwrap();
        assert!(matches!(
            settings.read("bank.json"),
            Err(Error::Unavailable(_))
        ));
        assert!(matches!(
            settings.list("", None, PageLimit::default()),
            Err(Error::Unavailable(_))
        ));
        assert!(matches!(
            settings.write("bank.json", b"two"),
            Err(Error::Unavailable(_))
        ));
        assert!(!elsewhere.exists());
    }

    #[test]
    fn a_missing_place_above_the_folder_is_not_an_empty_folder() {
        let (root, storage) = storage();
        let settings = storage.settings();
        let elsewhere = root.path().join("drive");
        symlink(&elsewhere, root.path().join("acme")).unwrap();
        assert!(matches!(
            settings.read("bank.json"),
            Err(Error::Unavailable(link)) if link == root.path().join("acme")
        ));
        assert!(matches!(
            settings.write("bank.json", b"one"),
            Err(Error::Unavailable(_))
        ));

        fs::create_dir(&elsewhere).unwrap();
        assert_eq!(settings.read("bank.json").unwrap(), None);
        settings.write("bank.json", b"one").unwrap();
        assert!(elsewhere.join("settings/bank.json").exists());
    }

    #[test]
    fn links_inside_the_folder_are_refused_and_kept() {
        let (root, storage) = storage();
        let settings = storage.settings();
        let outside = root.path().join("outside.json");
        fs::write(&outside, "outside").unwrap();
        fs::create_dir_all(settings.path()).unwrap();
        let link = settings.path().join("bank.json");
        symlink(&outside, &link).unwrap();
        symlink(root.path(), settings.path().join("credentials")).unwrap();
        assert!(matches!(settings.read("bank.json"), Err(Error::Linked(_))));
        assert!(matches!(
            settings.write("bank.json", b"new"),
            Err(Error::Linked(_))
        ));
        assert!(matches!(
            settings.remove("bank.json"),
            Err(Error::Linked(_))
        ));
        assert!(matches!(
            settings.read("credentials/outside.json"),
            Err(Error::Linked(_))
        ));
        assert!(matches!(
            settings.list("credentials", None, PageLimit::default()),
            Err(Error::Linked(_))
        ));
        assert!(link.is_symlink());
        assert_eq!(fs::read(&outside).unwrap(), b"outside");
    }
}
