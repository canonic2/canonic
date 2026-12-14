#![cfg(feature = "test-support")]

use canonic_testrun_host::archive::Archive;

#[test]
fn dependent_test_targets_can_create_an_archive() {
    let root = tempfile::tempdir().unwrap();
    let archive = Archive::create(root.path()).unwrap();
    assert_eq!(archive.session_directory(), Some(root.path()));
    assert!(root.path().join("outcomes").is_dir());
}
