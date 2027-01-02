//! Listing a folder one page at a time.

use crate::storage;
use canonic_storage_kit::{Error, Page, PageLimit};

#[test]
fn pages_follow_each_other_without_gaps_or_repeats() {
    let (_root, storage) = storage();
    let settings = storage.settings();
    for name in ["c", "a", "e", "b"] {
        settings.write(name, b"").unwrap();
    }
    let limit = PageLimit::new(2).unwrap();
    let first = settings.list("", None, limit).unwrap();
    assert_eq!(first.names, ["a", "b"]);
    assert_eq!(first.next.as_deref(), Some("b"));

    // The position survives changes to the folder between two pages.
    settings.remove("b").unwrap();
    settings.write("d", b"").unwrap();
    let second = settings.list("", first.next.as_deref(), limit).unwrap();
    assert_eq!(second.names, ["c", "d"]);
    let last = settings.list("", second.next.as_deref(), limit).unwrap();
    assert_eq!(
        last,
        Page {
            names: vec!["e".into()],
            next: None,
        }
    );
}

#[test]
fn a_full_last_page_has_no_next_page() {
    let (_root, storage) = storage();
    let settings = storage.settings();
    for name in ["a", "b"] {
        settings.write(name, b"").unwrap();
    }
    let page = settings.list("", None, PageLimit::new(2).unwrap()).unwrap();
    assert_eq!(page.names, ["a", "b"]);
    assert_eq!(page.next, None);
}

#[test]
fn limits_and_positions_are_checked() {
    for limit in [0, 101] {
        assert!(matches!(
            PageLimit::new(limit),
            Err(Error::InvalidLimit(refused)) if refused == limit
        ));
    }
    assert_eq!(PageLimit::new(100).unwrap(), PageLimit::MAX);
    let (_root, storage) = storage();
    assert!(matches!(
        storage
            .settings()
            .list("", Some("../bank"), PageLimit::default()),
        Err(Error::InvalidName(_))
    ));
}
