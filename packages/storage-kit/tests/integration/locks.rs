//! Locks between holders. Separate handles exclude each other the same way
//! whether one process or two opened them.

use crate::storage;
use canonic_storage_kit::Error;
use std::{
    thread,
    time::{Duration, Instant},
};

#[test]
fn a_held_lock_excludes_others_until_it_is_dropped() {
    let (_root, storage) = storage();
    let held = storage.lock("settings", Duration::ZERO).unwrap();
    assert!(matches!(
        storage.lock("settings", Duration::ZERO),
        Err(Error::Busy(name)) if name == "settings"
    ));
    let other = storage.lock("other", Duration::ZERO).unwrap();
    drop(other);
    drop(held);
    drop(storage.lock("settings", Duration::ZERO).unwrap());
}

#[test]
fn locks_stay_on_this_computer_and_out_of_reach() {
    let (_root, storage) = storage();
    let _held = storage.lock("settings", Duration::ZERO).unwrap();
    assert!(!storage.settings().path().exists());
    let state = storage.state();
    assert!(state.path().join(".locks/settings.lock").exists());
    assert!(matches!(
        state.remove(".locks/settings.lock"),
        Err(Error::InvalidName(_))
    ));
}

#[cfg(unix)]
#[test]
fn a_link_in_place_of_a_lock_is_refused() {
    let (root, storage) = storage();
    drop(storage.lock("settings", Duration::ZERO).unwrap());
    let lock = storage.state().path().join(".locks/settings.lock");
    let elsewhere = root.path().join("elsewhere");
    std::fs::remove_file(&lock).unwrap();
    std::os::unix::fs::symlink(&elsewhere, &lock).unwrap();
    assert!(matches!(
        storage.lock("settings", Duration::ZERO),
        Err(Error::Linked(_))
    ));
    assert!(!elsewhere.exists());
}

#[test]
fn a_wait_ends_when_its_time_is_up() {
    let (_root, storage) = storage();
    let _held = storage.lock("settings", Duration::ZERO).unwrap();
    let wait = Duration::from_millis(50);
    let started = Instant::now();
    assert!(matches!(
        storage.lock("settings", wait),
        Err(Error::Busy(_))
    ));
    assert!(started.elapsed() >= wait);
}

#[test]
fn a_lock_keeps_every_change_when_several_writers_share_a_file() {
    let (_root, storage) = storage();
    let settings = storage.settings();
    thread::scope(|scope| {
        for _ in 0..4 {
            scope.spawn(|| {
                for _ in 0..5 {
                    let _lock = storage.lock("settings", Duration::from_secs(30)).unwrap();
                    let current = settings.read("count").unwrap();
                    let mut next = current.clone().unwrap_or_default();
                    next.push(b'x');
                    settings
                        .replace("count", &next, current.as_deref())
                        .unwrap();
                }
            });
        }
    });
    assert_eq!(settings.read("count").unwrap().unwrap().len(), 20);
}

#[test]
fn a_lock_name_must_work_on_every_platform() {
    let (_root, storage) = storage();
    for name in ["../settings", "a/b", "Settings", ""] {
        assert!(matches!(
            storage.lock(name, Duration::ZERO),
            Err(Error::InvalidName(_))
        ));
    }
}
