//! Which folders an application gets.

use crate::{names, storage};
use canonic_storage_kit::{Error, Storage};
use std::{collections::BTreeSet, path::Path};

fn paths(storage: &Storage) -> [&Path; 5] {
    [
        storage.settings().path(),
        storage.data().path(),
        storage.state().path(),
        storage.cache().path(),
        storage.runtime().path(),
    ]
}

#[test]
fn each_kind_of_file_has_its_own_folder_named_after_the_application() {
    let storage = Storage::for_user("acme-storage-test").unwrap();
    let paths = paths(&storage);
    assert_eq!(BTreeSet::from(paths).len(), 5);
    for path in paths {
        assert!(path.is_absolute(), "{}", path.display());
        assert!(
            path.iter().any(|part| part == "acme-storage-test"),
            "{}",
            path.display()
        );
    }
    // Moving the settings must not move anything else with them.
    for path in &paths[1..] {
        assert!(!path.starts_with(paths[0]), "{}", path.display());
    }
}

#[cfg(target_os = "macos")]
#[test]
fn macos_folders_follow_the_library_layout() {
    let home = std::env::home_dir().unwrap();
    let storage = Storage::for_user("acme").unwrap();
    let support = home.join("Library/Application Support/acme");
    assert_eq!(
        paths(&storage),
        [
            support.join("settings").as_path(),
            &support.join("data"),
            &support.join("state"),
            &home.join("Library/Caches/acme"),
            &support.join("run"),
        ]
    );
}

#[cfg(target_os = "linux")]
#[test]
fn linux_folders_follow_the_xdg_layout() {
    use std::{env, path::PathBuf};
    let set = |variable| {
        env::var_os(variable)
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
    };
    let home = env::home_dir().unwrap();
    let base = |variable, default| set(variable).unwrap_or_else(|| home.join(default));
    let state = base("XDG_STATE_HOME", ".local/state").join("acme");
    let runtime =
        set("XDG_RUNTIME_DIR").map_or_else(|| state.join(".run"), |base| base.join("acme"));
    assert_eq!(
        paths(&Storage::for_user("acme").unwrap()),
        [
            base("XDG_CONFIG_HOME", ".config").join("acme").as_path(),
            &base("XDG_DATA_HOME", ".local/share").join("acme"),
            &state,
            &base("XDG_CACHE_HOME", ".cache").join("acme"),
            &runtime,
        ]
    );
}

#[cfg(windows)]
#[test]
fn windows_settings_roam_and_everything_else_stays_local() {
    use std::{env, path::PathBuf};
    let base = |variable| PathBuf::from(env::var_os(variable).unwrap()).join("acme");
    let local = base("LOCALAPPDATA");
    assert_eq!(
        paths(&Storage::for_user("acme").unwrap()),
        [
            base("APPDATA").as_path(),
            &local.join("data"),
            &local.join("state"),
            &local.join("cache"),
            &local.join("run"),
        ]
    );
}

#[test]
fn an_application_name_must_work_on_every_platform() {
    for name in ["", "Acme", "../acme", "acme/tool", "nul"] {
        assert!(
            matches!(Storage::for_user(name), Err(Error::InvalidName(refused)) if refused == name),
            "{name}"
        );
    }
}

#[test]
fn a_chosen_root_holds_every_folder_and_nothing_is_created_early() {
    let (root, storage) = storage();
    for path in paths(&storage) {
        assert!(path.starts_with(root.path()), "{}", path.display());
    }
    assert_eq!(storage.settings().read("bank.json").unwrap(), None);
    assert_eq!(names(storage.settings(), ""), [""; 0]);
    assert!(!storage.data().remove("bank.json").unwrap());
    assert_eq!(std::fs::read_dir(root.path()).unwrap().count(), 0);
    assert!(!storage.settings().remove("bank.json").unwrap());

    let runtime = storage.runtime().prepare().unwrap();
    assert!(runtime.is_dir());
}
